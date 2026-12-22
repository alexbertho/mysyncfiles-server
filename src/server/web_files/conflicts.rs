//! Versions set aside by the web editor, signed requests for those kept by the
//! local client, and bounded name checks shared with browser uploads.
use super::*;
use crate::{conflict_protocol::*, local_fs::Mirror, model::valid_path, server};
use axum::extract::DefaultBodyLimit;
use std::collections::HashSet;

const STORE: &str = "web";
const REPLACED: &str = "replaced";
const LOOKUP_LIMIT: usize = 50;
pub(in crate::server) const LOOKUP_BYTES: usize = 512 * 1024;
// Replaced files are not conflicts. They have their own budget, so that large
// uploads can never prevent the editor from preserving a rejected version.
const REPLACED_BYTES: u64 = 1024 * 1024 * 1024;
const REPLACED_FILES: usize = 4096;

pub(super) fn router() -> Router<Arc<ServerState>> {
    Router::new()
        .route("/conflicts", get(page))
        .route("/v1/web/conflicts", get(list))
        .route("/v1/web/conflicts/{id}", get(read))
        .route("/v1/web/conflicts/resolve", post(resolve))
        .route("/v1/web/conflicts/tickets", post(ticket))
        .route(
            "/v1/web/files/lookup",
            post(lookup).layer(DefaultBodyLimit::max(LOOKUP_BYTES)),
        )
}

fn changed() -> ApiError {
    failure(StatusCode::CONFLICT, "conflict_changed")
}

async fn list(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
) -> Result<Json<Conflicts>, ApiError> {
    browser(&state, &headers, false)?;
    state
        .blocking(move |state| {
            authorize(&state.db.lock().unwrap(), &headers)?;
            let none = HashSet::new();
            Mirror::open(&state.data_dir)
                .and_then(|mirror| {
                    mirror.conflicts(STORE, |origin| {
                        let db = state.db.lock().unwrap();
                        Ok(free_path(&db, origin.copies(), &none)?)
                    })
                })
                .map(Json)
                .map_err(ApiError::internal)
        })
        .await
}

async fn read(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Content>, ApiError> {
    browser(&state, &headers, false)?;
    state
        .blocking(move |state| {
            authorize(&state.db.lock().unwrap(), &headers)?;
            let copy = Mirror::open(&state.data_dir)
                .and_then(|mirror| mirror.conflict(STORE, &id))
                .map_err(ApiError::internal)?
                .ok_or_else(changed)?;
            Ok(Json(Content {
                id,
                text: copy.text().map_err(ApiError::internal)?,
                version: copy.version,
            }))
        })
        .await
}

async fn ticket(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(operation): Json<Operation>,
) -> Result<Json<serde_json::Value>, ApiError> {
    browser(&state, &headers, true)?;
    if !operation.valid() {
        return Err(failure(StatusCode::BAD_REQUEST, "invalid_operation"));
    }
    let audience = web_status::public_origin(&state)?;
    let db = state.db.lock().unwrap();
    if matches!(operation, Operation::Resolve { .. }) {
        directories::grant(&db, &headers)?;
    } else {
        authorize(&db, &headers)?;
    }
    let session = web_status::named_session(&db, &headers, COOKIE)?;
    // The client only knows its enrollment: the ticket of another device, or
    // of a previous pairing of this one, is refused there.
    let enrollment = db
        .query_row(
            "SELECT enrollment_id FROM web_file_grants WHERE session_hash=?1",
            [&session.hash],
            |r| r.get(0),
        )
        .map_err(ApiError::internal)?;
    let ticket = Ticket::new(audience, enrollment, operation, now())
        .and_then(|ticket| ticket.sign(&state.origin_key))
        .map_err(ApiError::internal)?;
    Ok(Json(serde_json::json!({"ticket": ticket})))
}

async fn resolve(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(operation): Json<Operation>,
) -> Result<Json<Resolved>, ApiError> {
    browser(&state, &headers, true)?;
    let valid = operation.valid();
    let Operation::Resolve {
        id,
        version,
        resolution,
        revision,
        sha256,
    } = operation
    else {
        return Err(failure(StatusCode::BAD_REQUEST, "invalid_operation"));
    };
    if !valid {
        return Err(failure(StatusCode::BAD_REQUEST, "invalid_operation"));
    }
    state
        .blocking(move |state| {
            directories::grant(&state.db.lock().unwrap(), &headers)?;
            // One resolution at a time per copy, across browsers.
            let _guard = server::lock_upload(&state, &format!("conflict:{id}"))
                .map_err(|_| failure(StatusCode::CONFLICT, "conflict_busy"))?;
            let find = || {
                let copy = Mirror::open(&state.data_dir)
                    .and_then(|mirror| mirror.conflict(STORE, &id))
                    .map_err(ApiError::internal)?;
                copy.filter(|copy| copy.version == version)
                    .ok_or_else(changed)
            };
            let mut copy = find()?;
            let path = match resolution {
                Resolution::KeepServer => None,
                Resolution::KeepMine => {
                    if copy.origin.truncated || copy.origin.directory.is_some() {
                        return Err(failure(StatusCode::CONFLICT, "original_unavailable"));
                    }
                    let path = copy.origin.path.clone();
                    publish(&state, &headers, &mut copy.file, &path, revision, |db| {
                        let current =
                            server::stored_entry(db, &path).map_err(ApiError::internal)?;
                        let digest = current
                            .filter(|entry| !entry.public.deleted)
                            .and_then(|entry| entry.public.sha256);
                        if digest != sha256 {
                            return Err(failure(StatusCode::CONFLICT, "revision_changed"));
                        }
                        Ok(())
                    })?;
                    Some(path)
                }
                Resolution::KeepBoth => {
                    let mut refused = HashSet::new();
                    loop {
                        let (path, base) = {
                            let db = state.db.lock().unwrap();
                            let path = free_path(&db, copy.origin.copies(), &refused)
                                .map_err(ApiError::internal)?
                                .ok_or_else(|| failure(StatusCode::CONFLICT, "copy_unavailable"))?;
                            let base = uploads::available(&db, &path, None)?;
                            (path, base)
                        };
                        match publish(&state, &headers, &mut copy.file, &path, base, |_| Ok(())) {
                            Ok(()) => break Some(path),
                            // Another device just took this name.
                            Err(error) if error.1 == "revision_changed" && refused.len() < 4 => {
                                refused.insert(path);
                            }
                            Err(error) => return Err(error),
                        }
                    }
                }
            };
            // Published first: a crash here leaves an extra copy, never none.
            // The database lock excludes the editor from emptied directories.
            let _db = state.db.lock().unwrap();
            let copy = find()?;
            copy.entry.remove().map_err(ApiError::internal)?;
            copy.remove_empty_parents();
            Ok(Json(Resolved { path }))
        })
        .await
}

fn publish(
    state: &ServerState,
    headers: &HeaderMap,
    source: &mut std::fs::File,
    path: &str,
    base: i64,
    check: impl FnOnce(&Connection) -> Result<(), ApiError>,
) -> Result<(), ApiError> {
    let mut temp = editor::EditFile::create(state)?;
    source
        .seek(SeekFrom::Start(0))
        .map_err(ApiError::internal)?;
    std::io::copy(source, &mut temp.file).map_err(ApiError::internal)?;
    temp.file.sync_all().map_err(ApiError::internal)?;
    let (digest, size) = server::hash_upload(&temp.path).map_err(ApiError::internal)?;
    server::commit_upload_checked(state, path, base, &temp.path, digest, size, |db| {
        directories::grant(db, headers)?;
        check(db)?;
        server::check_path_namespace(db, path)
            .map_err(|_| failure(StatusCode::CONFLICT, "path_conflict"))?;
        let current = server::stored_entry(db, path).map_err(ApiError::internal)?;
        if current.map_or(0, |entry| entry.public.revision) != base {
            return Err(failure(StatusCode::CONFLICT, "revision_changed"));
        }
        Ok(())
    })
    .map(|_| ())
}

/// Called in the transaction which replaces this file, just before its blob is
/// unreferenced. A failure must refuse the replacement.
pub(super) fn preserve_replaced(
    state: &ServerState,
    entry: &server::StoredEntry,
) -> Result<(), ApiError> {
    let blob = entry
        .blob
        .as_deref()
        .ok_or_else(|| ApiError::internal("missing blob"))?;
    let mirror = Mirror::open(&state.data_dir).map_err(ApiError::internal)?;
    let mut total = entry.public.size.unwrap_or(0).max(0) as u64;
    let mut count = 0;
    let complete = mirror
        .visit_conflicts(REPLACED, |_, file| {
            total = total.saturating_add(file.metadata()?.len());
            count += 1;
            Ok(())
        })
        .map_err(ApiError::internal)?;
    if !complete || total > REPLACED_BYTES || count >= REPLACED_FILES {
        return Err(failure(
            StatusCode::INSUFFICIENT_STORAGE,
            "replaced_storage_full",
        ));
    }
    let preserved: anyhow::Result<()> = (|| {
        let blob = Mirror::open(&state.data_dir.join("blobs"))?
            .entry(blob, false)?
            .ok_or_else(|| anyhow::anyhow!("missing blob"))?;
        let (destination, _) =
            mirror.conflict_entry(&format!("{REPLACED}/{}", entry.public.path))?;
        Ok(blob.link_to(&destination)?)
    })();
    preserved.map_err(|error| {
        eprintln!("replacement refused, previous version not preserved: {error:#}");
        failure(StatusCode::INSUFFICIENT_STORAGE, "replaced_not_preserved")
    })
}

/// First name which is neither used on the server nor reserved by the caller.
fn free_path(
    db: &Connection,
    names: impl Iterator<Item = String>,
    reserved: &HashSet<String>,
) -> rusqlite::Result<Option<String>> {
    for path in names {
        if !reserved.contains(&path) {
            match occupant(db, &path)?.0 {
                "absent" => return Ok(Some(path)),
                "blocked" => return Ok(None),
                _ => {}
            }
        }
    }
    Ok(None)
}

fn occupant(
    db: &Connection,
    path: &str,
) -> rusqlite::Result<(&'static str, Option<server::StoredEntry>)> {
    let entry = server::stored_entry(db, path)?;
    if entry.as_ref().is_some_and(|entry| !entry.public.deleted) {
        return Ok(("file", entry));
    }
    for (index, _) in path.match_indices('/') {
        if server::stored_entry(db, &path[..index])?.is_some_and(|entry| !entry.public.deleted) {
            return Ok(("blocked", entry));
        }
    }
    let directory: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM entries WHERE path>=?1 AND path<?2 AND deleted=0)",
        params![format!("{path}/"), format!("{path}0")],
        |r| r.get(0),
    )?;
    Ok((if directory { "directory" } else { "absent" }, entry))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lookup {
    paths: Vec<String>,
    /// Names the browser is about to use itself.
    #[serde(default)]
    reserved: Vec<String>,
}

#[derive(Debug, Serialize)]
struct Found {
    path: String,
    kind: &'static str,
    revision: i64,
    sha256: Option<String>,
    size: Option<i64>,
    updated_at: Option<i64>,
    copy_path: Option<String>,
}

/// Exact names only, whatever the page of the listing on display. The answer
/// is advisory: publication repeats the check in its own transaction.
async fn lookup(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(input): Json<Lookup>,
) -> Result<Json<Vec<Found>>, ApiError> {
    browser(&state, &headers, true)?;
    state
        .blocking(move |state| {
            let db = state.db.lock().unwrap();
            authorize(&db, &headers)?;
            if input.paths.len() > LOOKUP_LIMIT
                || input.reserved.len() > LOOKUP_LIMIT
                || !input
                    .paths
                    .iter()
                    .chain(&input.reserved)
                    .all(|path| valid_path(path))
            {
                return Err(failure(StatusCode::BAD_REQUEST, "invalid_request"));
            }
            let mut reserved: HashSet<String> = input.reserved.into_iter().collect();
            let mut found = Vec::with_capacity(input.paths.len());
            for path in input.paths {
                let (kind, entry) = occupant(&db, &path).map_err(ApiError::internal)?;
                let names = (1..=MAX_COPIES).filter_map(|n| numbered_path(&path, n, false));
                let copy_path = free_path(&db, names, &reserved).map_err(ApiError::internal)?;
                // Two files of one request never share a proposed name.
                reserved.extend(copy_path.clone());
                let live = entry.as_ref().filter(|entry| !entry.public.deleted);
                let updated_at = live
                    .map(|_| {
                        db.query_row(
                            "SELECT updated_at FROM entries WHERE path=?1",
                            [&path],
                            |r| r.get(0),
                        )
                    })
                    .transpose()
                    .map_err(ApiError::internal)?;
                found.push(Found {
                    kind,
                    revision: entry.as_ref().map_or(0, |entry| entry.public.revision),
                    sha256: live.and_then(|entry| entry.public.sha256.clone()),
                    size: live.and_then(|entry| entry.public.size),
                    updated_at,
                    copy_path,
                    path,
                });
            }
            Ok(Json(found))
        })
        .await
}

#[cfg(test)]
mod tests;
