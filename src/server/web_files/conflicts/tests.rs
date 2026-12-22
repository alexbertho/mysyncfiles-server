use super::super::tests::{Fixture, checked};
use super::*;
use crate::{auth_protocol::hash, web_status_protocol::Challenge};
use anyhow::Result;
use std::io::Write;

async fn manager(f: &Fixture) -> Result<HeaderMap> {
    let headers = f.browser().await?;
    f.grant(&headers, "files.read").await?;
    f.grant(&headers, "files.manage").await?;
    // Fixture entries have revision one, the server only assigns later ones.
    f.state
        .db
        .lock()
        .unwrap()
        .execute("UPDATE meta SET value=1 WHERE key='generation'", [])?;
    Ok(headers)
}

fn set_aside(f: &Fixture, path: &str, content: &[u8]) -> Result<()> {
    let mirror = Mirror::open(&f.state.data_dir)?;
    let mut temp = mirror.download_file()?;
    temp.file.write_all(content)?;
    let (entry, _) = mirror.conflict_entry(path)?;
    Ok(temp.entry.move_to(&entry)?)
}

async fn listed(f: &Fixture, headers: &HeaderMap) -> Result<Vec<Conflict>> {
    let list = checked(list(State(f.state.clone()), headers.clone()).await)?.0;
    assert!(list.complete);
    Ok(list.conflicts)
}

async fn settle(
    f: &Fixture,
    headers: &HeaderMap,
    copy: &Conflict,
    resolution: Resolution,
    server: (i64, Option<&[u8]>),
) -> Result<Option<String>, ApiError> {
    resolve(
        State(f.state.clone()),
        headers.clone(),
        Json(Operation::Resolve {
            id: copy.id.clone(),
            version: copy.version.clone(),
            resolution,
            revision: server.0,
            sha256: server.1.map(hash),
        }),
    )
    .await
    .map(|value| value.0.path)
}

fn stored(f: &Fixture, path: &str) -> Result<Option<Vec<u8>>> {
    let entry = server::stored_entry(&f.state.db.lock().unwrap(), path)?;
    entry
        .filter(|entry| !entry.public.deleted)
        .map(|entry| {
            Ok(std::fs::read(
                f.state.data_dir.join("blobs").join(entry.blob.unwrap()),
            )?)
        })
        .transpose()
}

#[tokio::test]
async fn reading_and_resolving_need_their_own_grants_and_browser() -> Result<()> {
    let f = Fixture::new()?;
    f.entry("a.py", b"server")?;
    set_aside(&f, "web/a.py", b"mine")?;
    let anonymous = f.browser().await?;
    assert!(
        list(State(f.state.clone()), anonymous.clone())
            .await
            .is_err()
    );
    let reader = f.browser().await?;
    f.grant(&reader, "files.read").await?;
    // Upload consent does not allow a resolution either.
    f.grant(&reader, "files.write").await?;
    let copy = listed(&f, &reader).await?.remove(0);
    let content = |headers: HeaderMap| read(State(f.state.clone()), Path(copy.id.clone()), headers);
    assert!(content(anonymous.clone()).await.is_err());
    assert_eq!(
        checked(content(reader.clone()).await)?.0.text.as_deref(),
        Some("mine")
    );
    for resolution in [
        Resolution::KeepBoth,
        Resolution::KeepServer,
        Resolution::KeepMine,
    ] {
        assert_eq!(
            settle(&f, &reader, &copy, resolution, (1, Some(b"server")))
                .await
                .unwrap_err()
                .1,
            "files_manage_required"
        );
    }
    let sign =
        |headers: HeaderMap, operation| ticket(State(f.state.clone()), headers, Json(operation));
    let operation = Operation::Resolve {
        id: copy.id.clone(),
        version: copy.version.clone(),
        resolution: Resolution::KeepServer,
        revision: 1,
        sha256: None,
    };
    assert!(sign(anonymous, Operation::List {}).await.is_err());
    assert_eq!(
        sign(reader.clone(), operation.clone()).await.unwrap_err().1,
        "files_manage_required"
    );
    assert!(
        sign(reader.clone(), Operation::Read { id: "../x".into() })
            .await
            .is_err()
    );
    f.grant(&reader, "files.manage").await?;
    for name in ["origin", "x-mysync-web", "sec-fetch-site"] {
        let mut forged = reader.clone();
        forged.insert(name, "forged".parse()?);
        assert!(list(State(f.state.clone()), forged.clone()).await.is_err());
        assert!(sign(forged.clone(), Operation::List {}).await.is_err());
        assert!(
            settle(&f, &forged, &copy, Resolution::KeepServer, (1, None))
                .await
                .is_err()
        );
    }
    let value = checked(sign(reader.clone(), operation.clone()).await)?.0;
    let value = value["ticket"].as_str().unwrap();
    let key = f.state.origin_key.verifying_key();
    let audience = "https://sync.example.test";
    let claims = Ticket::verify(value, &key, audience, "enrollment", now())?;
    assert_eq!(claims.operation, operation);
    assert!(Ticket::verify(value, &key, audience, "other", now()).is_err());
    // It grants nothing when submitted as a proof, whatever its operation.
    assert!(Challenge::verify(value, &key, audience, now()).is_err());
    server::revoke_device(&f.state, "test-device")?;
    assert!(sign(reader.clone(), operation).await.is_err());
    assert!(
        settle(&f, &reader, &copy, Resolution::KeepServer, (1, None))
            .await
            .is_err()
    );
    assert_eq!(stored(&f, "a.py")?.unwrap(), b"server");
    Ok(())
}

#[tokio::test]
async fn each_resolution_applies_to_the_displayed_versions_only() -> Result<()> {
    let f = Fixture::new()?;
    let h = manager(&f).await?;
    f.entry("dir/a.py", b"server")?;
    f.entry("dir/a (1).py", b"taken")?;
    set_aside(&f, "web/dir/a.py", b"both")?;
    let copy = listed(&f, &h).await?.remove(0);
    assert_eq!(copy.path, "dir/a.py");
    assert_eq!(copy.copy_path.as_deref(), Some("dir/a (2).py"));
    assert_eq!(copy.size, 4);
    assert_eq!(
        checked(settle(&f, &h, &copy, Resolution::KeepBoth, (1, Some(b"server"))).await)?
            .as_deref(),
        Some("dir/a (2).py")
    );
    assert_eq!(stored(&f, "dir/a (2).py")?.unwrap(), b"both");
    assert_eq!(stored(&f, "dir/a.py")?.unwrap(), b"server");
    assert!(listed(&f, &h).await?.is_empty());
    assert!(
        !f.state.data_dir.join(".mysync-conflicts/web").exists(),
        "emptied directories are removed"
    );
    assert_eq!(
        settle(&f, &h, &copy, Resolution::KeepBoth, (1, Some(b"server")))
            .await
            .unwrap_err()
            .1,
        "conflict_changed"
    );

    set_aside(&f, "web/dir/a.py", b"mine")?;
    let copy = listed(&f, &h).await?.remove(0);
    for stale in [
        (1, Some(&b"other"[..])),
        (0, None),
        (9, Some(&b"server"[..])),
    ] {
        assert_eq!(
            settle(&f, &h, &copy, Resolution::KeepMine, stale)
                .await
                .unwrap_err()
                .1,
            "revision_changed"
        );
    }
    assert_eq!(stored(&f, "dir/a.py")?.unwrap(), b"server");
    checked(settle(&f, &h, &copy, Resolution::KeepMine, (1, Some(b"server"))).await)?;
    assert_eq!(stored(&f, "dir/a.py")?.unwrap(), b"mine");
    assert!(listed(&f, &h).await?.is_empty());

    // A copy edited after its display is never discarded.
    set_aside(&f, "web/dir/a.py", b"old")?;
    let copy = listed(&f, &h).await?.remove(0);
    let store = f.state.data_dir.join(".mysync-conflicts/web/dir");
    let file = std::fs::read_dir(&store)?.next().unwrap()?.path();
    std::fs::write(&file, b"new")?;
    assert_eq!(
        settle(&f, &h, &copy, Resolution::KeepServer, (1, None))
            .await
            .unwrap_err()
            .1,
        "conflict_changed"
    );
    let copy = listed(&f, &h).await?.remove(0);
    checked(settle(&f, &h, &copy, Resolution::KeepServer, (1, None)).await)?;
    assert!(!file.exists());
    assert_eq!(stored(&f, "dir/a.py")?.unwrap(), b"mine");

    // The server file has been deleted since: restoring mine is explicit too.
    f.state
        .db
        .lock()
        .unwrap()
        .execute("UPDATE entries SET deleted=1 WHERE path='dir/a.py'", [])?;
    set_aside(&f, "web/dir/a.py", b"restored")?;
    let copy = listed(&f, &h).await?.remove(0);
    let revision = server::stored_entry(&f.state.db.lock().unwrap(), "dir/a.py")?
        .unwrap()
        .public
        .revision;
    assert_eq!(
        settle(
            &f,
            &h,
            &copy,
            Resolution::KeepMine,
            (revision, Some(b"mine"))
        )
        .await
        .unwrap_err()
        .1,
        "revision_changed"
    );
    checked(settle(&f, &h, &copy, Resolution::KeepMine, (revision, None)).await)?;
    assert_eq!(stored(&f, "dir/a.py")?.unwrap(), b"restored");
    // No publication left a temporary file behind.
    assert_eq!(std::fs::read_dir(f.state.data_dir.join("tmp"))?.count(), 0);
    Ok(())
}

#[tokio::test]
async fn truncated_or_blocked_names_never_replace_a_file() -> Result<()> {
    let f = Fixture::new()?;
    let h = manager(&f).await?;
    let name = format!("{}.py", "x".repeat(250));
    f.entry(&"x".repeat(213), b"unrelated")?;
    set_aside(&f, &format!("web/{name}"), b"mine")?;
    let copy = listed(&f, &h).await?.remove(0);
    assert!(copy.truncated);
    assert_eq!(copy.path, "x".repeat(213));
    assert_eq!(
        settle(&f, &h, &copy, Resolution::KeepMine, (1, Some(b"unrelated")))
            .await
            .unwrap_err()
            .1,
        "original_unavailable"
    );
    let path = checked(settle(&f, &h, &copy, Resolution::KeepBoth, (1, None)).await)?.unwrap();
    assert_eq!(stored(&f, &path)?.unwrap(), b"mine");
    // The parent directory became a file: there is nowhere to add the copy.
    f.entry("parent", b"file")?;
    set_aside(&f, "web/parent/a.py", b"mine")?;
    let copy = listed(&f, &h).await?.remove(0);
    assert_eq!(copy.copy_path, None);
    assert_eq!(
        settle(&f, &h, &copy, Resolution::KeepBoth, (0, None))
            .await
            .unwrap_err()
            .1,
        "copy_unavailable"
    );
    assert_eq!(
        settle(&f, &h, &copy, Resolution::KeepMine, (0, None))
            .await
            .unwrap_err()
            .1,
        "path_conflict"
    );
    assert_eq!(listed(&f, &h).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn text_is_detected_from_content_and_replaced_files_are_not_conflicts() -> Result<()> {
    let f = Fixture::new()?;
    let h = manager(&f).await?;
    for (content, text) in [
        ("é\n".as_bytes().to_vec(), true),
        (vec![b'a'; TEXT_BYTES], true),
        (vec![b'a'; TEXT_BYTES + 1], false),
        (b"a\0b".to_vec(), false),
        (vec![0xff], false),
    ] {
        set_aside(&f, "web/a.py", &content)?;
        let copy = listed(&f, &h).await?.remove(0);
        let value =
            checked(read(State(f.state.clone()), Path(copy.id.clone()), h.clone()).await)?.0;
        assert_eq!(value.version, copy.version);
        assert_eq!(
            value.text,
            text.then(|| String::from_utf8(content).unwrap())
        );
        checked(settle(&f, &h, &copy, Resolution::KeepServer, (0, None)).await)?;
    }
    set_aside(&f, "replaced/a.py", b"previous")?;
    assert!(listed(&f, &h).await?.is_empty());
    let id = hash(
        std::fs::read_dir(f.state.data_dir.join(".mysync-conflicts/replaced"))?
            .next()
            .unwrap()?
            .file_name()
            .to_str()
            .unwrap(),
    );
    assert!(
        read(State(f.state.clone()), Path(id), h.clone())
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn lookup_is_exact_bounded_and_proposes_distinct_names() -> Result<()> {
    let f = Fixture::new()?;
    let h = f.browser().await?;
    let ask = |headers: HeaderMap, paths: Vec<String>, reserved: Vec<String>| {
        lookup(
            State(f.state.clone()),
            headers,
            Json(Lookup { paths, reserved }),
        )
    };
    assert!(ask(h.clone(), vec!["a".into()], vec![]).await.is_err());
    f.grant(&h, "files.read").await?;
    f.entry("README.md", b"one")?;
    f.entry("dir/file", b"two")?;
    f.entry("gone", b"three")?;
    f.state
        .db
        .lock()
        .unwrap()
        .execute("UPDATE entries SET deleted=1 WHERE path='gone'", [])?;
    let paths = ["README.md", "README.md", "dir", "dir/file/x", "gone", "new"];
    let found = checked(
        ask(
            h.clone(),
            paths.map(String::from).to_vec(),
            vec!["README (1).md".into()],
        )
        .await,
    )?
    .0;
    let summary: Vec<_> = found
        .iter()
        .map(|item| (item.kind, item.revision, item.copy_path.as_deref()))
        .collect();
    assert_eq!(
        summary,
        [
            ("file", 1, Some("README (2).md")),
            ("file", 1, Some("README (3).md")),
            ("directory", 0, Some("dir (1)")),
            ("blocked", 0, None),
            ("absent", 1, Some("gone (1)")),
            ("absent", 0, Some("new (1)")),
        ]
    );
    assert_eq!(found[0].sha256.as_deref(), Some(hash(b"one").as_str()));
    assert_eq!((found[4].size, found[4].updated_at), (None, None));
    for paths in [
        vec!["../escape".into()],
        vec![".mysync-conflicts/web/a".into()],
        vec!["a".into(); LOOKUP_LIMIT + 1],
    ] {
        assert!(ask(h.clone(), paths.clone(), vec![]).await.is_err());
        assert!(ask(h.clone(), vec![], paths).await.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn replaced_files_have_a_separate_bounded_budget() -> Result<()> {
    let f = Fixture::new()?;
    f.entry("a.bin", b"previous")?;
    let entry = server::stored_entry(&f.state.db.lock().unwrap(), "a.bin")?.unwrap();
    checked(preserve_replaced(&f.state, &entry))?;
    let store = f.state.data_dir.join(".mysync-conflicts/replaced");
    let copy = std::fs::read_dir(&store)?.next().unwrap()?.path();
    assert_eq!(std::fs::read(&copy)?, b"previous");
    // A sparse file reaches the limit without using the disk.
    std::fs::File::create(store.join("large"))?.set_len(REPLACED_BYTES - 15)?;
    assert_eq!(
        preserve_replaced(&f.state, &entry).unwrap_err().1,
        "replaced_storage_full"
    );
    std::fs::File::create(store.join("large"))?.set_len(REPLACED_BYTES - 16)?;
    checked(preserve_replaced(&f.state, &entry))?;
    std::fs::remove_dir_all(&store)?;
    let outside = tempfile::tempdir()?;
    std::os::unix::fs::symlink(outside.path(), &store)?;
    assert!(preserve_replaced(&f.state, &entry).is_err());
    assert_eq!(std::fs::read_dir(outside.path())?.count(), 0);
    Ok(())
}
