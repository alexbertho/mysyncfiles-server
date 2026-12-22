mod common;
use anyhow::{Context, Result};
use mysyncfiles::{
    client::{
        self, Api, ClientConfig,
        conflicts::Storage,
        local_api::{BridgeProfile, LocalBridge},
    },
    web_status_protocol::*,
};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

struct Device {
    config: ClientConfig,
    profile: PathBuf,
}
impl Device {
    async fn new(server: &mut common::TestServer, base: &Path, name: &str) -> Result<Self> {
        let identity = server.add_device(name).await?;
        let root = base.join(name);
        std::fs::create_dir(&root)?;
        let mut config = common::config(&server.url, &root, identity);
        config.web_files_enabled = true;
        config.web_uploads_enabled = true;
        let profile = base.join(format!("{name}.json"));
        std::fs::write(&profile, serde_json::to_vec(&config)?)?;
        Ok(Self { config, profile })
    }
    fn write(&self, path: &str, content: &str) -> Result<()> {
        Ok(std::fs::write(self.config.root.join(path), content)?)
    }
    fn read(&self, path: &str) -> Result<String> {
        Ok(std::fs::read_to_string(self.config.root.join(path))?)
    }
    async fn sync(&self) -> Result<usize> {
        Ok(client::sync(&self.profile).await?.conflicts)
    }
    async fn bridge(&self) -> Result<LocalBridge> {
        // The previous guard may still be releasing the loopback port.
        tokio::time::sleep(Duration::from_millis(30)).await;
        LocalBridge::start_many(vec![BridgeProfile {
            api: Arc::new(Api::new(&self.config)?),
            activity: Arc::new(Mutex::new(DaemonState::Idle)),
            storage: Some(Storage {
                config_path: self.profile.clone(),
                root: self.config.root.clone(),
            }),
        }])
    }
}

struct Browser {
    http: Client,
    url: String,
    cookie: String,
}
impl Browser {
    async fn open(url: &str) -> Result<Self> {
        let http = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(20))
            .build()?;
        let page = http
            .get(format!("{url}/conflicts"))
            .send()
            .await?
            .error_for_status()?;
        let cookie = page.headers()["set-cookie"].to_str()?;
        Ok(Self {
            cookie: cookie.split(';').next().unwrap().to_owned(),
            url: url.to_owned(),
            http,
        })
    }
    async fn web(&self, method: Method, path: &str, body: Value) -> Result<(StatusCode, Value)> {
        let mut request = self
            .http
            .request(method.clone(), format!("{}{path}", self.url))
            .header("cookie", &self.cookie)
            .header("origin", &self.url)
            .header("x-mysync-web", "1");
        if method == Method::POST {
            request = request.json(&body);
        }
        let response = request.send().await?;
        Ok((response.status(), response.json().await?))
    }
    async fn grant(&self, base: &str) -> Result<Value> {
        let (_, challenge) = self
            .web(Method::POST, &format!("{base}/challenges"), json!({}))
            .await?;
        let response = self
            .http
            .get(format!("http://127.0.0.1:{PORT}/v1/status"))
            .header("origin", &self.url)
            .header(BRIDGE_HEADER, "1")
            .header(
                CHALLENGE_HEADER,
                challenge["ticket"].as_str().context("ticket")?,
            )
            .send()
            .await?;
        Ok(response.json().await?)
    }
    async fn ticket(&self, operation: Value) -> Result<(StatusCode, Value)> {
        self.web(Method::POST, "/v1/web/conflicts/tickets", operation)
            .await
    }
    async fn bridge(&self, ticket: &Value) -> Result<(StatusCode, Value)> {
        let response = self
            .http
            .post(format!("http://127.0.0.1:{PORT}/v1/conflicts"))
            .header("origin", &self.url)
            .header(BRIDGE_HEADER, "1")
            .json(ticket)
            .send()
            .await?;
        Ok((response.status(), response.json().await?))
    }
    async fn local(&self, operation: Value) -> Result<(StatusCode, Value)> {
        let (status, ticket) = self.ticket(operation).await?;
        assert_eq!(status, StatusCode::OK, "{ticket}");
        self.bridge(&ticket).await
    }
    async fn server_file(&self, path: &str) -> Result<Value> {
        let (_, found) = self
            .web(
                Method::POST,
                "/v1/web/files/lookup",
                json!({"paths": [path]}),
            )
            .await?;
        Ok(found[0].clone())
    }
    /// The only local conflict, with the server version shown next to it.
    async fn conflict(&self) -> Result<(Value, Value)> {
        let (status, list) = self.local(json!({"action": "list"})).await?;
        assert_eq!(status, StatusCode::OK, "{list}");
        assert_eq!(list["conflicts"].as_array().context("list")?.len(), 1);
        let copy = list["conflicts"][0].clone();
        let server = self
            .server_file(copy["path"].as_str().context("path")?)
            .await?;
        Ok((copy, server))
    }
}

fn resolve(copy: &Value, server: &Value, resolution: &str) -> Value {
    json!({"action": "resolve", "id": copy["id"], "version": copy["version"],
        "resolution": resolution, "revision": server["revision"], "sha256": server["sha256"]})
}

/// Both devices change the same synchronized file; the first one wins.
async fn diverge(first: &Device, second: &Device, remote: &str, local: &str) -> Result<()> {
    first.sync().await?;
    second.sync().await?;
    first.write("notes.txt", remote)?;
    first.sync().await?;
    second.write("notes.txt", local)?;
    assert_eq!(second.sync().await?, 1);
    assert_eq!(second.read("notes.txt")?, remote);
    Ok(())
}

#[tokio::test]
async fn local_conflicts_are_listed_and_resolved_through_the_bridge() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut server = common::TestServer::start(&temp.path().join("server")).await?;
    let first = Device::new(&mut server, temp.path(), "first").await?;
    let mut second = Device::new(&mut server, temp.path(), "second").await?;
    first.write("notes.txt", "base\n")?;
    diverge(&first, &second, "remote\n", "local\n").await?;

    let browser = Browser::open(&server.url).await?;
    assert_eq!(
        browser.ticket(json!({"action": "list"})).await?.0,
        StatusCode::UNAUTHORIZED
    );
    let bridge = second.bridge().await?;
    browser.grant("/v1/web/files").await?;
    let (copy, shown) = browser.conflict().await?;
    assert_eq!(copy["path"], "notes.txt");
    assert_eq!(copy["copy_path"], "notes (1).txt");
    assert_eq!(shown["kind"], "file");
    let (_, ticket) = browser
        .ticket(json!({"action": "read", "id": copy["id"]}))
        .await?;
    let (status, content) = browser.bridge(&ticket).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content["text"], "local\n");
    assert_eq!(content["version"], copy["version"]);
    assert_eq!(
        browser.bridge(&ticket).await?.0,
        StatusCode::CONFLICT,
        "one use only"
    );
    // Nor can it stand for a presence or grant proof.
    let replayed = browser
        .http
        .get(format!("http://127.0.0.1:{PORT}/v1/status"))
        .header("origin", &server.url)
        .header(BRIDGE_HEADER, "1")
        .header(CHALLENGE_HEADER, ticket["ticket"].as_str().unwrap())
        .send()
        .await?;
    assert_eq!(replayed.status(), StatusCode::FORBIDDEN);

    // Reading never authorizes a resolution, on the server or on the client.
    let keep_mine = resolve(&copy, &shown, "keep_mine");
    let (status, error) = browser.ticket(keep_mine.clone()).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(error["error"], "files_manage_required");
    assert_eq!(
        browser.grant("/v1/web/files/manage").await?["error"],
        "files_manage_disabled"
    );
    second.config.web_management_enabled = true;
    std::fs::write(&second.profile, serde_json::to_vec(&second.config)?)?;
    drop(bridge);
    let bridge = second.bridge().await?;
    browser.grant("/v1/web/files/manage").await?;
    let (_, ticket) = browser.ticket(keep_mine.clone()).await?;

    // Another approved device cannot use the ticket of this one.
    drop(bridge);
    let bridge = first.bridge().await?;
    let (status, error) = browser.bridge(&ticket).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(error["error"], "invalid_ticket");
    drop(bridge);
    let bridge = second.bridge().await?;

    let (status, value) = browser.local(keep_mine).await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(second.read("notes.txt")?, "local\n");
    assert_eq!(second.sync().await?, 0);
    first.sync().await?;
    assert_eq!(first.read("notes.txt")?, "local\n");
    let (_, list) = browser.local(json!({"action": "list"})).await?;
    assert_eq!(list["conflicts"], json!([]));

    // The server changes between the decision and the next synchronization:
    // the chosen version is set aside again, never written over the new one.
    diverge(&first, &second, "remote 2\n", "local 2\n").await?;
    let (copy, shown) = browser.conflict().await?;
    first.write("notes.txt", "remote 3\n")?;
    first.sync().await?;
    let stale = browser.server_file("notes.txt").await?;
    let (status, error) = browser.local(resolve(&copy, &stale, "keep_mine")).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error["error"], "sync_pending");
    let (status, _) = browser.local(resolve(&copy, &shown, "keep_mine")).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second.sync().await?, 1);
    assert_eq!(second.read("notes.txt")?, "remote 3\n");
    let (copy, shown) = browser.conflict().await?;

    let (status, value) = browser.local(resolve(&copy, &shown, "keep_both")).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["path"], "notes (1).txt");
    assert_eq!(second.sync().await?, 0);
    first.sync().await?;
    assert_eq!(first.read("notes (1).txt")?, "local 2\n");
    assert_eq!(first.read("notes.txt")?, "remote 3\n");

    // The local version of a file deleted elsewhere can come back.
    first.sync().await?;
    second.sync().await?;
    std::fs::remove_file(first.config.root.join("notes.txt"))?;
    first.sync().await?;
    second.write("notes.txt", "kept\n")?;
    assert_eq!(second.sync().await?, 1);
    let (copy, shown) = browser.conflict().await?;
    assert_eq!(shown["kind"], "absent");
    assert_eq!(shown["sha256"], Value::Null);
    let (status, _) = browser.local(resolve(&copy, &shown, "keep_mine")).await?;
    assert_eq!(status, StatusCode::OK);
    second.sync().await?;
    first.sync().await?;
    assert_eq!(first.read("notes.txt")?, "kept\n");

    diverge(&first, &second, "remote 4\n", "local 4\n").await?;
    let (copy, shown) = browser.conflict().await?;
    // A resolution never waits for a running pass beyond the request deadline.
    let lock = std::fs::File::open(second.profile.with_extension("lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    let keep_server = resolve(&copy, &shown, "keep_server");
    let (status, error) = browser.local(keep_server.clone()).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error["error"], "sync_in_progress");
    drop(lock);
    assert_eq!(browser.local(keep_server).await?.0, StatusCode::OK);
    assert_eq!(second.sync().await?, 0);
    assert_eq!(second.read("notes.txt")?, "remote 4\n");
    let (_, list) = browser.local(json!({"action": "list"})).await?;
    assert_eq!(list["conflicts"], json!([]));

    // Revocation stops new tickets immediately.
    browser
        .web(Method::POST, "/v1/web/files/logout", json!({}))
        .await?;
    assert_eq!(
        browser.ticket(json!({"action": "list"})).await?.0,
        StatusCode::UNAUTHORIZED
    );
    drop(bridge);
    Ok(())
}
