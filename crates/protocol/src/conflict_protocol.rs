//! Versions set aside by a conflict, and the only operations a browser may
//! request on them. Private paths are never accepted: a copy is named by the
//! digest of its location, and by the version of it that was displayed.
use crate::{
    auth_protocol::random_secret,
    model::valid_path,
    web_status_protocol::{CHALLENGE_SECONDS, open_ticket, sign_ticket, valid_secret},
};
use anyhow::{Result, ensure};
use ed25519_dalek::{SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

/// Both versions are compared as text up to this size, otherwise as metadata.
pub const TEXT_BYTES: usize = 256 * 1024;
pub const LIST_LIMIT: usize = 500;
pub const MAX_COPIES: u32 = 200;
const DOMAIN: &[u8] = b"mysync/web-conflict-ticket/v1\n";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    KeepBoth,
    KeepServer,
    KeepMine,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    // Braces: serde ignores unknown fields next to a unit variant.
    List {},
    Read {
        id: String,
    },
    Resolve {
        id: String,
        version: String,
        resolution: Resolution,
        /// Server state displayed with the copy: revision zero for a path it
        /// never had, and no digest when the file is deleted or absent.
        revision: i64,
        sha256: Option<String>,
    },
}

impl Operation {
    pub fn valid(&self) -> bool {
        match self {
            Self::List {} => true,
            Self::Read { id } => valid_secret(id),
            Self::Resolve {
                id,
                version,
                revision,
                sha256,
                ..
            } => {
                valid_secret(id)
                    && valid_secret(version)
                    && *revision >= 0
                    && sha256
                        .as_ref()
                        .is_none_or(|digest| *revision > 0 && valid_secret(digest))
            }
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Conflict {
    pub id: String,
    pub version: String,
    pub path: String,
    /// The original name may have been shortened to fit the private suffix.
    pub truncated: bool,
    /// The file belonged to a whole directory displaced by a server file.
    pub directory: bool,
    pub size: u64,
    pub modified_at: i64,
    /// Where keeping both versions would currently add this one.
    pub copy_path: Option<String>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
pub struct Conflicts {
    pub conflicts: Vec<Conflict>,
    /// False when a limit was reached or an item could not be examined.
    pub complete: bool,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Content {
    pub id: String,
    pub version: String,
    /// Absent unless the whole copy is UTF-8 text within `TEXT_BYTES`.
    pub text: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Resolved {
    /// Where the copy now lives, or nothing when it was discarded.
    pub path: Option<String>,
}

/// Authorizes one operation on one enrollment for a minute. Its own signature
/// domain makes it unusable as a presence or grant challenge, and conversely.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Ticket {
    pub version: u8,
    pub ticket_id: String,
    pub audience: String,
    pub enrollment_id: String,
    pub operation: Operation,
    pub issued_at: i64,
    pub expires_at: i64,
}

impl Ticket {
    pub fn new(
        audience: String,
        enrollment_id: String,
        operation: Operation,
        time: i64,
    ) -> Result<Self> {
        Ok(Self {
            version: 1,
            ticket_id: random_secret()?,
            audience,
            enrollment_id,
            operation,
            issued_at: time,
            expires_at: time + CHALLENGE_SECONDS,
        })
    }

    pub fn sign(&self, key: &SigningKey) -> Result<String> {
        sign_ticket(DOMAIN, self, key)
    }

    pub fn verify(
        ticket: &str,
        key: &VerifyingKey,
        audience: &str,
        enrollment_id: &str,
        time: i64,
    ) -> Result<Self> {
        let claims: Self = open_ticket(DOMAIN, ticket, key)?;
        ensure!(
            claims.version == 1 && valid_secret(&claims.ticket_id) && claims.operation.valid(),
            "invalid_ticket"
        );
        ensure!(claims.audience == audience, "wrong_audience");
        ensure!(claims.enrollment_id == enrollment_id, "wrong_device");
        ensure!(
            claims.issued_at >= time - CHALLENGE_SECONDS
                && claims.issued_at <= time + 5
                && claims.expires_at > time
                && claims.expires_at <= claims.issued_at.saturating_add(CHALLENGE_SECONDS),
            "ticket_expired"
        );
        Ok(claims)
    }
}

/// `report.txt` becomes `report (1).txt`. The stem is shortened when needed to
/// keep the 255-byte component limit; a directory has no extension to preserve.
pub fn numbered_path(path: &str, number: u32, directory: bool) -> Option<String> {
    let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
    let suffix = format!(" ({number})");
    let (stem, extension) = match name.rfind('.') {
        Some(index) if index > 0 && !directory => name.split_at(index),
        _ => (name, ""),
    };
    // An implausibly long "extension" is part of the name.
    let (stem, extension) = if extension.len() > 64 {
        (name, "")
    } else {
        (stem, extension)
    };
    let mut length = stem.len().min(255 - suffix.len() - extension.len());
    while !stem.is_char_boundary(length) {
        length -= 1;
    }
    let name = format!("{}{suffix}{extension}", &stem[..length]);
    let path = if parent.is_empty() {
        name
    } else {
        format!("{parent}/{name}")
    };
    valid_path(&path).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_status_protocol::Challenge;

    #[test]
    fn tickets_bind_operation_device_audience_and_time() -> Result<()> {
        let key = SigningKey::from_bytes(&[7; 32]);
        let audience = "https://sync.example.com";
        let operation = Operation::Resolve {
            id: "a".repeat(64),
            version: "b".repeat(64),
            resolution: Resolution::KeepMine,
            revision: i64::MAX,
            sha256: Some("c".repeat(64)),
        };
        let claims = Ticket::new(audience.into(), "enrollment".into(), operation, 100)?;
        let ticket = claims.sign(&key)?;
        let verify = |ticket: &str, audience: &str, device: &str, time| {
            Ticket::verify(ticket, &key.verifying_key(), audience, device, time)
        };
        assert_eq!(verify(&ticket, audience, "enrollment", 100)?, claims);
        for (audience, device, time) in [
            ("https://other.example.com", "enrollment", 100),
            (audience, "other", 100),
            (audience, "enrollment", 94),
            (audience, "enrollment", 160),
        ] {
            assert!(verify(&ticket, audience, device, time).is_err());
        }
        let other = SigningKey::from_bytes(&[8; 32]);
        assert!(verify(&claims.sign(&other)?, audience, "enrollment", 100).is_err());
        // Neither ticket kind can stand for the other, even with equal claims.
        assert!(Challenge::verify(&ticket, &key.verifying_key(), audience, 100).is_err());
        let foreign = sign_ticket(b"mysync/web-status-challenge/v1\n", &claims, &key)?;
        assert!(verify(&foreign, audience, "enrollment", 100).is_err());
        Ok(())
    }

    #[test]
    fn operations_refuse_paths_and_inconsistent_server_versions() {
        let parse = |value: serde_json::Value| {
            serde_json::from_value::<Operation>(value).is_ok_and(|operation| operation.valid())
        };
        let id = "a".repeat(64);
        assert!(parse(serde_json::json!({"action":"list"})));
        assert!(parse(serde_json::json!({"action":"read","id":id})));
        for value in [
            serde_json::json!({"action":"list","path":"x"}),
            serde_json::json!({"action":"read","id":"../escape"}),
            serde_json::json!({"action":"read","id":id,"path":"x"}),
            serde_json::json!({"action":"resolve","id":id,"version":id,"resolution":"delete","revision":1,"sha256":id}),
            serde_json::json!({"action":"resolve","id":id,"version":id,"resolution":"keep_mine","revision":0,"sha256":id}),
            serde_json::json!({"action":"resolve","id":id,"version":id,"resolution":"keep_mine","revision":-1,"sha256":null}),
        ] {
            assert!(!parse(value));
        }
    }

    #[test]
    fn numbered_names_keep_extensions_and_component_limits() {
        for (path, directory, expected) in [
            ("README.md", false, "README (2).md"),
            ("a/archive.tar.gz", false, "a/archive.tar (2).gz"),
            (".profile", false, ".profile (2)"),
            ("a.b/plain", false, "a.b/plain (2)"),
            ("docs.v1", true, "docs.v1 (2)"),
        ] {
            assert_eq!(numbered_path(path, 2, directory).as_deref(), Some(expected));
        }
        let long = format!("{}.txt", "é".repeat(125));
        let numbered = numbered_path(&long, 200, false).unwrap();
        assert!(numbered.len() <= 255 && numbered.ends_with(" (200).txt"));
        let long = format!("a.{}", "x".repeat(250));
        assert_eq!(numbered_path(&long, 1, false).unwrap().len(), 255);
    }
}
