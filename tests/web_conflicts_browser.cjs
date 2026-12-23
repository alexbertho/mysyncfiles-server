// Conflicts page regressions with an isolated, simulated server and bridge.
// Tickets, confinement and resolutions are covered by the Rust suites.
// NODE_PATH=/path/to/node_modules node tests/web_conflicts_browser.cjs
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const crypto = require("node:crypto");
const {chromium, firefox} = require("playwright");
const origin = "https://sync.example.test";
const root = path.join(__dirname, "../web");
const csp = fs.readFileSync(path.join(__dirname, "../src/server/web_status.rs"), "utf8").match(/const CSP: &str = "([^"]+)"/)[1];
const screenshotDir = process.env.MYSYNC_SCREENSHOTS;
const hash = value => crypto.createHash("sha256").update(value).digest("hex");
const at = value => Date.parse(value) / 1000;
const python = "def calculer_total(valeurs):\n    total = 0\n    for valeur in valeurs:\n        total += valeur\n    return total\n\nvaleurs = [4, 8, 15]\nresultat = calculer_total(valeurs)\nprint(resultat)\n";
const edited = python.replace("[4, 8, 15]", "[4, 8, 15, 16, 23, 42]").replace("print(resultat)", 'print(f"Somme : {resultat}")');
// A stored version and the server file currently at its path.
const conflict = (source, name, mine, server, options = {}) => {
  const [, stem, extension] = /^(.*?)(\.[^./]*)?$/.exec(name);
  return {source, mine: Buffer.from(mine), server: server === null ? null : Buffer.from(server), revision: 8, server_time: at("2026-12-19T15:12:00Z"),
    id: hash(`${source}/${name}`), version: hash(`version ${name} ${mine.length}`), path: name, truncated: false, directory: false,
    modified_at: at("2026-12-19T15:08:00Z"), copy_path: `${stem} (1)${extension || ""}`, ...options};
};
const fixtures = () => [
  conflict("web", "Projets/Exemples/calcul.py", edited, python),
  conflict("local", "Projets/notes-projet.bin", Buffer.alloc(5120, 0), Buffer.alloc(6144, 1), {revision: 14, modified_at: at("2026-12-21T17:42:00Z"), server_time: at("2026-12-21T18:05:00Z")}),
  conflict("local", "Projets/Soutenance/presentation.pdf", "%PDF-1.4\0mine", "%PDF-1.4\0server", {modified_at: at("2026-12-20T10:20:00Z")}),
];

async function run(type, name) {
  const executablePath = name === "chromium" ? process.env.MYSYNC_CHROMIUM : process.env.MYSYNC_FIREFOX;
  const browser = await type.launch({headless: true, ...(name === "chromium" ? {channel: "chromium"} : {}), ...(executablePath ? {executablePath} : {})});
  console.log(`${name} ${browser.version()}`);
  let counter = 0;
  async function setup(options = {}) {
    const context = await browser.newContext({viewport: options.viewport || {width: 1280, height: 800}, timezoneId: "Europe/Paris",
      colorScheme: options.dark ? "dark" : "light", deviceScaleFactor: options.scale || 1});
    const page = await context.newPage(), errors = [], violations = [];
    page.on("pageerror", error => errors.push(error.message));
    page.on("console", message => { if (message.type() === "error" && /Content Security Policy|Refused to|violates/.test(message.text())) violations.push(message.text()); });
    let conflicts = options.conflicts || fixtures(), manage = options.manage !== false, bridge = options.bridge || "normal", session = true;
    const tickets = new Map(), resolved = [], bridged = [], uploadedBodies = [];
    let failure;
    const listed = source => ({conflicts: conflicts.filter(item => item.source === source).map(({id, version, path, truncated, directory, mine, modified_at, copy_path}) =>
      ({id, version, path, truncated, directory, size: mine.length, modified_at, copy_path})), complete: true});
    const text = bytes => { if (bytes.length > 262144 || bytes.includes(0)) return null; try { return new TextDecoder("utf-8", {fatal: true}).decode(bytes); } catch (_) { return null; } };
    // The same operations, for the server store or through a bridge ticket.
    const perform = (source, operation) => {
      if (operation.action === "list") return [200, listed(source)];
      const item = conflicts.find(item => item.source === source && item.id === operation.id);
      if (!item) return [409, {error: "conflict_changed"}];
      if (operation.action === "read") return [200, {id: item.id, version: item.version, text: text(item.mine)}];
      if (failure) { const [status, error] = failure; failure = undefined; if (!status) return []; return [status, {error}]; }
      if (operation.version !== item.version) return [409, {error: "conflict_changed"}];
      if (operation.resolution === "keep_mine") {
        assert.equal(operation.revision, item.revision, "the displayed revision is confirmed");
        assert.equal(operation.sha256, item.server && hash(item.server));
      }
      resolved.push({source, path: item.path, resolution: operation.resolution});
      conflicts = conflicts.filter(other => other !== item);
      return [200, {path: operation.resolution === "keep_server" ? null : operation.resolution === "keep_both" ? item.copy_path : item.path}];
    };
    if (name === "chromium") await context.grantPermissions(["local-network-access"], {origin}).catch(() => {});
    await context.route("http://127.0.0.1:47831/**", async route => {
      const request = route.request(), headers = {"Access-Control-Allow-Origin": origin, "Access-Control-Allow-Headers": "Content-Type, X-MySync-Bridge, X-MySync-Challenge", "Access-Control-Allow-Private-Network": "true"};
      if (bridge === "offline") { await route.abort(); return; }
      const local = new URL(request.url()).pathname === "/v1/conflicts";
      // Older clients refuse this preflight, which the page sees as a failed request.
      if (local && bridge === "old") { await route.abort(); return; }
      if (request.method() === "OPTIONS") { await route.fulfill({status: 204, headers}); return; }
      assert.equal(request.headers()["x-mysync-bridge"], "1");
      if (!local) {
        const challenge = request.headers()["x-mysync-challenge"];
        if (challenge === "manage-ticket" && bridge !== "manage_disabled") { manage = true; await route.fulfill({headers, json: {}}); return; }
        await route.fulfill({status: 403, headers, json: {error: challenge ? "files_manage_disabled" : "challenge_required"}}); return;
      }
      const operation = tickets.get(request.postDataJSON().ticket);
      assert.ok(operation, "every ticket is used once");
      tickets.delete(request.postDataJSON().ticket); bridged.push(operation.action);
      if (bridge === "busy") { await route.fulfill({status: 409, headers, json: {error: "sync_in_progress"}}); return; }
      const [status, json] = perform("local", operation);
      if (!status) { await route.abort(); return; }
      await route.fulfill({status, headers, json});
    });
    await context.route(`${origin}/**`, async route => {
      const request = route.request(), url = new URL(request.url()), body = request.method() === "POST" ? request.postData() : "";
      const asset = ["/files", "/conflicts", "/status"].includes(url.pathname) ? "index.html" : url.pathname.slice(1);
      if (["index.html", "theme.js", "atlas.js", "conflicts.js", "status.js", "editor.js", "editor.css", "status.css", "atlas-icons.svg", "atlas-brand.png", "atlas-brand-dark.png"].includes(asset)) {
        const contentType = {html: "text/html", js: "text/javascript", css: "text/css", svg: "image/svg+xml", png: "image/png"}[asset.split(".").pop()];
        await route.fulfill({contentType, headers: {"Content-Security-Policy": csp}, body: fs.readFileSync(path.join(root, asset))}); return;
      }
      assert.equal(request.headers()["x-mysync-web"], "1");
      uploadedBodies.push(body);
      const expires = Math.floor(Date.now() / 1000) + 1800, reply = (json, status = 200) => route.fulfill({status, json});
      if (url.pathname === "/v1/web/session") { await reply({}); return; }
      if (!session) { await reply({error: "session_expired"}, 401); return; }
      if (url.pathname === "/v1/web/files/session") { await reply({device_name: "Approved fixture", expires_at: expires, renew_at: expires - 300, download_limit: 268435456, chunk_bytes: 8388608, upload_limit: 268435456, manage_limit: 10000}); return; }
      if (url.pathname === "/v1/web/files/entries") { await reply({entries: [], next: null}); return; }
      if (url.pathname.startsWith("/v1/web/files/manage/")) {
        if (url.pathname.endsWith("/challenges")) await reply({challenge_id: "a".repeat(64), ticket: "manage-ticket"});
        else if (manage) await reply({});
        else await reply({error: url.pathname.endsWith("/session") ? "files_manage_required" : "pending"}, url.pathname.endsWith("/session") ? 403 : 202);
        return;
      }
      if (url.pathname === "/v1/web/files/lookup") {
        const {paths} = JSON.parse(body); assert.ok(paths.length <= 50);
        await reply(paths.map(name => {
          const item = conflicts.find(item => item.path === name);
          return item.server ? {path: name, kind: "file", revision: item.revision, sha256: hash(item.server), size: item.server.length, updated_at: item.server_time, copy_path: item.copy_path} :
            {path: name, kind: "absent", revision: item.revision, sha256: null, size: null, updated_at: null, copy_path: item.copy_path};
        })); return;
      }
      if (url.pathname === "/v1/web/files/chunk") {
        const item = conflicts.find(item => item.path === url.searchParams.get("path"));
        assert.equal(url.searchParams.get("revision"), String(item.revision));
        await route.fulfill({body: item.server, contentType: "application/octet-stream"}); return;
      }
      if (url.pathname === "/v1/web/conflicts") { await reply(listed("web")); return; }
      if (url.pathname === "/v1/web/conflicts/tickets") {
        const operation = JSON.parse(body), ticket = crypto.randomUUID();
        if (operation.action === "resolve") assert.equal(manage, true, "resolutions need the management grant");
        tickets.set(ticket, operation); await reply({ticket}); return;
      }
      if (url.pathname === "/v1/web/conflicts/resolve") { assert.equal(manage, true); const [status, json] = perform("web", JSON.parse(body)); if (!status) await route.abort(); else await reply(json, status); return; }
      const read = /^\/v1\/web\/conflicts\/([a-f0-9]{64})$/.exec(url.pathname);
      if (read) { const [status, json] = perform("web", {action: "read", id: read[1]}); await reply(json, status); return; }
      throw Error(`Unexpected URL ${url.pathname}`);
    });
    const open = async (url = "/conflicts") => { await page.goto(`${origin}${url}`); };
    await open(options.url);
    return {page, context, resolved, bridged, open, sent: () => uploadedBodies, fail: (...value) => failure = value, setBridge: value => bridge = value, setSession: value => session = value,
      change: update => conflicts = conflicts.map(update), setConflicts: value => conflicts = value,
      async capture(label) { if (screenshotDir) { fs.mkdirSync(screenshotDir, {recursive: true}); await page.screenshot({path: path.join(screenshotDir, `${name}-${label}.png`)}); } },
      async finish(label) {
        assert.deepEqual(errors, [], "JavaScript errors"); assert.deepEqual(violations, [], "CSP violations");
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true, "no horizontal overflow");
        await context.close(); console.log(`  ${++counter}. ${label}: passed`);
      }};
  }
  const row = (page, label) => page.locator("#conflicts-rows").getByRole("button", {name: new RegExp(label.replace(".", "\\."))});
  try {
    {
      const t = await setup({url: "/files"}); const {page} = t;
      await page.locator("#conflicts-nav").waitFor();
      assert.equal(await page.locator("#conflicts-count").textContent(), "3");
      assert.deepEqual(await page.locator("#sidebar nav a:visible").evaluateAll(links => links.map(link => link.id)), ["files-nav", "conflicts-nav", "status-nav"]);
      await page.locator("#conflicts-nav").click();
      await page.locator("#conflict-panel").waitFor();
      assert.equal(await page.locator("#conflicts-nav").getAttribute("aria-current"), "page");
      assert.equal(await page.locator("#conflict-name").textContent(), "notes-projet.bin", "the newest conflict opens first");
      assert.match(await page.locator("#conflict-panel .versions").textContent(), /6 Ko · révision 14.*5 Ko · mise de côté/s);
      assert.equal(await page.locator("#conflict-confirm").textContent(), "Conserver les deux");
      assert.match(await page.locator("#conflict-both-hint").textContent(), /notes-projet \(1\)\.bin$/);
      await t.capture("conflicts-binary");
      // Text is recognized from both contents: the layout follows the selection.
      await row(page, "calcul.py").click(); await page.locator("#conflict-compare").waitFor();
      assert.equal(await page.locator("#conflict-panel").isVisible(), false);
      assert.match(await page.locator("#compare-path").textContent(), /2 différences$/);
      assert.deepEqual(await page.locator(".line-removed .line-text").allTextContents(), ["Serveur : valeurs = [4, 8, 15]", "Serveur : print(resultat)"]);
      assert.deepEqual(await page.locator(".line-added .line-number").allTextContents(), ["7", "9"]);
      await t.capture("conflicts-text");
      await row(page, "presentation.pdf").click(); await page.locator("#conflict-panel").waitFor();
      assert.equal(await page.locator("#conflict-compare").isVisible(), false);
      // Other pages keep the badge; coming back shows the list with its server versions.
      await page.locator("#files-nav").click(); await page.locator("#explorer").waitFor();
      assert.equal(await page.locator("#conflicts-page").isVisible(), false);
      assert.equal(await page.locator("#conflicts-count").textContent(), "3");
      await page.locator("#refresh").click(); await page.locator("#status-nav").click();
      await page.locator("#conflicts-nav").click(); await page.locator("#conflict-panel").waitFor();
      assert.equal(await page.locator("#conflict-name").textContent(), "presentation.pdf");
      assert.match(await page.locator("#conflict-server-size").textContent(), /révision/);
      await page.locator("#search").fill("calcul"); await page.waitForFunction(() => document.querySelectorAll("#conflicts-rows tr").length === 1);
      await page.locator("#files-nav").click();
      assert.equal(await page.locator("#search").inputValue(), "", "each page keeps its own search");
      await page.locator("#conflicts-nav").click();
      assert.equal(await page.locator("#search").inputValue(), "calcul");
      await t.finish("badge, list and display chosen from the contents");
    }
    {
      const t = await setup(); const {page} = t;
      await page.locator("#conflict-panel").waitFor();
      const radios = page.locator("#conflict-panel input");
      await radios.first().focus(); await page.keyboard.press("ArrowDown"); await page.keyboard.press("ArrowDown");
      assert.equal(await page.locator("#conflict-confirm").textContent(), "Garder ma version");
      await page.keyboard.press("Enter");
      await page.waitForFunction(() => document.querySelector("#conflicts-count").textContent === "2");
      assert.match(await page.locator("#toast-message").textContent(), /prochaine synchronisation/);
      await page.waitForFunction(() => document.activeElement.id === "conflicts-title");
      await row(page, "calcul.py").click(); await page.locator("#conflict-compare").waitFor();
      await page.getByRole("button", {name: "Garder le serveur"}).click();
      await page.waitForFunction(() => document.querySelector("#conflicts-count").textContent === "1");
      await page.locator("#conflict-panel").waitFor();
      await page.locator("#conflict-confirm").click();
      await page.locator("#conflicts-empty").waitFor();
      assert.equal(await page.locator("#conflicts-nav").isVisible(), false, "the entry disappears without conflicts");
      assert.equal(await page.locator("#conflict-panel").isVisible(), false);
      assert.deepEqual(t.resolved.map(({source, resolution}) => [source, resolution]), [["local", "keep_mine"], ["web", "keep_server"], ["local", "keep_both"]]);
      await t.finish("three resolutions, keyboard selection and empty state");
    }
    {
      const hostile = '<img src=x onerror="document.title=1">\n<script>document.title=2</script>\n';
      const t = await setup({conflicts: [conflict("local", "a<b>.html", `${hostile}secret local\r\n`, `${hostile}server\r\n`)]}); const {page} = t;
      await page.locator("#conflict-compare").waitFor();
      assert.equal(await page.locator("#conflict-compare img, #conflict-compare script").count(), 0);
      assert.match(await page.locator("#compare-lines").textContent(), /<img src=x/);
      assert.ok(!t.sent().some(body => body?.includes("secret local")), "local contents never reach the server");
      assert.deepEqual(t.bridged, ["list", "read"]);
      await t.finish("contents are inert text and stay on this device");
    }
    for (const bridge of ["offline", "old"]) {
      const t = await setup({bridge}); const {page} = t;
      await page.locator("#conflict-compare").waitFor();
      assert.equal(await page.locator("#conflicts-count").textContent(), "1");
      assert.match(await page.locator("#conflicts-note").textContent(), /ne répond pas ou doit être mis à jour/);
      assert.equal(await page.locator("#conflicts-message").isVisible(), false);
      await page.getByRole("button", {name: "Garder ma version"}).click();
      await page.locator("#conflicts-empty").waitFor();
      await t.finish(`web editor conflicts with a client ${bridge}`);
    }
    {
      const t = await setup({bridge: "busy"}); const {page} = t;
      await page.locator("#conflicts-note", {hasText: "Synchronisation en cours"}).waitFor();
      t.setBridge("normal");
      await page.waitForFunction(() => document.querySelector("#conflicts-count").textContent === "3");
      assert.equal(await page.locator("#conflicts-note").isVisible(), false);
      await t.finish("local conflicts appear once a synchronization ends");
    }
    {
      const t = await setup({manage: false, bridge: "manage_disabled"}); const {page} = t;
      await page.locator("#conflict-panel").waitFor(); await page.locator("#conflict-confirm").click();
      await page.locator("#conflict-panel .conflict-help").waitFor();
      assert.match(await page.locator("#conflict-panel .conflict-help").textContent(), /mysync web-files enable-manage/);
      assert.equal(t.resolved.length, 0);
      t.setBridge("normal"); await page.locator("#conflict-confirm").click();
      await page.waitForFunction(() => document.querySelector("#conflicts-count").textContent === "2");
      await t.finish("resolution consent is explained and requested once");
    }
    {
      const t = await setup(); const {page} = t;
      await page.locator("#conflict-panel").waitFor();
      for (const [status, code, message] of [[409, "local_changed", /a changé sur ce PC/], [409, "sync_in_progress", /synchronisation est en cours/], [409, "sync_pending", /pas encore reçu/], [0, "", /n’a pas confirmé/]]) {
        t.fail(status, code); await page.locator("#conflict-confirm").click();
        await page.locator("#conflict-panel .conflict-error", {hasText: message}).waitFor();
        assert.equal(await page.locator("#conflicts-count").textContent(), "3");
        assert.equal(await page.locator("#conflict-confirm").isEnabled(), true);
      }
      // A new server revision is loaded before the choice can be repeated.
      await row(page, "calcul.py").click(); await page.locator("#conflict-compare").waitFor();
      t.change(item => item.source === "web" ? {...item, revision: 9, server: Buffer.from("nouveau\n")} : item);
      t.fail(409, "revision_changed"); await page.getByRole("button", {name: "Garder ma version"}).click();
      await page.locator("#conflict-compare .conflict-error", {hasText: "Le fichier du serveur a changé"}).waitFor();
      assert.match(await page.locator("#compare-server").textContent(), /révision 9/);
      assert.match(await page.locator("#compare-lines").textContent(), /nouveau/);
      assert.equal(t.resolved.length, 0);
      t.setSession(false); await page.locator("#refresh").click();
      await page.locator("#access").waitFor();
      assert.equal(await page.locator("#conflicts-rows tr").count(), 0, "private names are removed");
      assert.equal(await page.locator("#compare-lines").textContent(), "");
      await t.finish("refused, stale and unconfirmed resolutions keep both versions");
    }
    {
      const t = await setup({conflicts: [
        conflict("local", `Archives/${"x".repeat(200)}`, "mine", "server", {truncated: true, copy_path: `Archives/${"x".repeat(200)} (1)`}),
        conflict("web", "supprime.py", "mine", null, {modified_at: at("2026-12-22T10:00:00Z")}),
        conflict("local", "docs/a.txt", "mine", "server", {directory: true, copy_path: "docs (1)/a.txt", modified_at: at("2026-12-18T10:00:00Z")}),
        conflict("local", "gros.txt", "a".repeat(262145), "b", {modified_at: at("2026-12-17T10:00:00Z")}),
      ]}); const {page} = t;
      await page.locator("#conflict-panel").waitFor();
      assert.equal(await page.locator("#conflict-server-date").textContent(), "Fichier supprimé");
      const mine = page.locator('#conflict-panel input[value="keep_mine"]');
      assert.equal(await mine.isEnabled(), true); assert.equal(await page.locator("#conflict-mine-label").textContent(), "Restaurer ma version");
      for (const [label, enabled, remark] of [["xxx", false, /trop long/], ["docs|a.txt", false, /dossier remplacé/], ["gros.txt", true, /^$/]]) {
        await page.locator("#conflicts-rows").getByRole("button", {name: new RegExp(label)}).click();
        await page.waitForFunction(value => document.querySelector("#conflict-name").textContent.match(value), label);
        assert.equal(await mine.isEnabled(), enabled, label); assert.match(await page.locator("#conflict-remark").textContent(), remark);
      }
      await page.locator("#search").fill("supp");
      assert.equal(await page.locator("#conflicts-rows tr").count(), 1);
      await page.locator("#search").fill("absent");
      assert.equal(await page.locator("#conflicts-empty-title").textContent(), "Aucun résultat");
      await t.finish("deleted, shortened, displaced and large files offer only safe choices");
    }
    {
      // Long unrelated files stay bounded, and long similar ones are folded.
      const lines = (count, value) => Array.from({length: count}, (_, index) => value(index)).join("\n");
      const same = lines(20000, index => `l${index}`);
      const t = await setup({conflicts: [conflict("web", "a.txt", same.replace("l9000\n", "changed\nadded\n"), same, {modified_at: at("2026-12-22T10:00:00Z")}),
        conflict("web", "b.txt", lines(30000, index => `m${index % 997}`), lines(30000, index => `s${index % 991}`)), conflict("web", "c.txt", "x\r\ny\nz", "x\ny\nz\n")]});
      const {page} = t;
      await page.locator("#conflict-compare").waitFor();
      assert.match(await page.locator("#compare-path").textContent(), /1 différence$/);
      assert.deepEqual(await page.locator(".line-fold").allTextContents(), ["8997 lignes identiques", "10996 lignes identiques"]);
      assert.deepEqual(await page.locator(".line-added .line-text").allTextContents(), ["Ma version : changed", "Ma version : added"]);
      const started = Date.now();
      await row(page, "b.txt").click(); await page.waitForFunction(() => document.querySelector("#compare-name").textContent === "b.txt");
      assert.ok(Date.now() - started < 8000, "bounded comparison");
      assert.equal(await page.locator(".line-row").count(), 4000);
      await row(page, "c.txt").click(); await page.waitForFunction(() => document.querySelector("#compare-name").textContent === "c.txt");
      assert.match(await page.locator("#compare-path").textContent(), /2 différences$/);
      assert.equal(await page.locator(".line-added .line-text").first().textContent(), "Ma version : x␍");
      await t.finish("bounded comparison, folding and line endings");
    }
    for (const viewport of [{width: 390, height: 844}, {width: 900, height: 800}]) {
      const t = await setup({viewport, dark: true}); const {page} = t;
      await page.locator("#conflicts-rows tr").nth(2).waitFor();
      assert.equal(await page.locator("#conflict-panel").isVisible(), false, "the list stays reachable");
      await t.capture(`conflicts-list-${viewport.width}`);
      await row(page, "notes-projet.bin").click(); await page.locator("#conflict-panel").waitFor();
      assert.equal(await page.locator("#conflicts-list").evaluate(node => node.inert), true);
      await t.capture(`conflicts-binary-${viewport.width}`);
      await page.keyboard.press("Escape");
      assert.equal(await page.locator("#conflict-panel").isVisible(), false);
      assert.match(await page.evaluate(() => document.activeElement.textContent), /notes-projet\.bin/);
      await row(page, "calcul.py").click(); await page.locator("#compare-lines .changed").first().waitFor();
      assert.equal(await page.locator("#conflicts-list").isVisible(), false);
      if (viewport.width < 760) assert.equal(await page.locator(".line-row:not(.changed) .line:visible").count(), 7);
      await t.capture(`conflicts-text-${viewport.width}`);
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      await page.locator("#compare-back").click();
      assert.equal(await page.locator("#conflicts-list").isVisible(), true);
      assert.match(await page.evaluate(() => document.activeElement.textContent), /calcul\.py/);
      await t.finish(`list, panel and single-column comparison at ${viewport.width}px`);
    }
    {
      const t = await setup({url: "/status"}); const {page} = t;
      await page.locator("#conflicts-nav").waitFor();
      t.setConflicts([]); await t.open("/files"); await page.locator("#explorer").waitFor();
      await page.waitForTimeout(300);
      assert.equal(await page.locator("#conflicts-nav").isVisible(), false);
      await t.finish("badge on the other pages");
    }
  } finally { await browser.close(); }
}
(async () => {
  const browsers = process.env.MYSYNC_BROWSER ? process.env.MYSYNC_BROWSER.split(",") : ["chromium", "firefox"];
  for (const name of browsers) await run({chromium, firefox}[name], name);
})().catch(error => { console.error(error); process.exitCode = 1; });
