"use strict";
// Conflicts set aside by the web editor come from the server, those of a
// synchronized folder from the client of this PC. Neither content is rendered
// as HTML, and local ones are never sent to the server.
window.MySyncConflicts = ({request, Failure, icon, kindIcon, basename, size, authorize, expired, toast, page}) => {
  const $ = id => document.getElementById(id);
  const textLimit = 262144, lookupLimit = 50, shownRows = 4000;
  const narrow = matchMedia("(max-width: 1100px)");
  const dateFormat = new Intl.DateTimeFormat("fr-FR", {dateStyle: "medium"});
  const hourFormat = new Intl.DateTimeFormat("fr-FR", {timeStyle: "short"});
  const day = value => dateFormat.format(new Date(value * 1000));
  const shortFormat = new Intl.DateTimeFormat("fr-FR", {day: "numeric", month: "short"});
  const shortDay = value => new Date(value * 1000).getFullYear() === new Date().getFullYear() ? shortFormat.format(new Date(value * 1000)) : day(value);
  const hour = value => hourFormat.format(new Date(value * 1000));
  const moment = value => value == null ? "Date inconnue" : `${day(value)}, ${hour(value)}`;
  const json = (method, body) => ({method, headers: {"Content-Type": "application/json"}, body: JSON.stringify(body)});
  const plural = (count, word) => `${count} ${word}${count === 1 ? "" : "s"}`;
  const hash = value => typeof value === "string" && /^[a-f0-9]{64}$/.test(value);
  const natural = value => Number.isSafeInteger(value) && value >= 0;
  const time = value => value == null || natural(value) && value <= 8640000000000;
  const path = value => typeof value === "string" && value.length > 0 && value.length <= 8192;
  let items = [], filter = "", selected, listing, reading, resolving, retry, attempts = 0, loaded = 0, closed = false, compared = false;

  async function bridge(operation, signal, limit) {
    const {ticket} = await request("/v1/web/conflicts/tickets", {signal, ...json("POST", operation)});
    if (typeof ticket !== "string" || ticket.length > 4096) throw new Failure("invalid_response");
    let local;
    try {
      const options = json("POST", {ticket});
      local = await request("http://127.0.0.1:47831/v1/conflicts", {local: true, signal, limit, timeout: 15000, ...options,
        headers: {...options.headers, "X-MySync-Bridge": "1"}});
    } catch (_) { throw new Failure("bridge_unavailable"); }
    if (!local.response.ok) throw new Failure(typeof local.data.error === "string" ? local.data.error : "bridge_unavailable");
    return local.data;
  }
  function entries(value, source) {
    if (!Array.isArray(value.conflicts) || value.conflicts.length > 500 || !value.conflicts.every(item =>
      item && hash(item.id) && hash(item.version) && path(item.path) && natural(item.size) && item.modified_at != null && time(item.modified_at) &&
      (item.copy_path === null || path(item.copy_path)) && typeof item.truncated === "boolean" && typeof item.directory === "boolean"))
      throw new Failure("invalid_response");
    return value.conflicts.map(item => ({...item, source, key: `${source}:${item.id}`}));
  }
  // The server version shown next to each conflict, and later confirmed by the
  // revision and digest sent with a resolution.
  async function compareWithServer(list, signal) {
    const known = list.filter(item => !item.truncated && !item.directory);
    for (let start = 0; start < known.length; start += lookupLimit) {
      const part = known.slice(start, start + lookupLimit);
      const found = await request("/v1/web/files/lookup", {signal, limit: 1024 * 1024, ...json("POST", {paths: part.map(item => item.path)})});
      if (!Array.isArray(found) || found.length !== part.length || !found.every((value, index) => value.path === part[index].path &&
        ["file", "directory", "blocked", "absent"].includes(value.kind) && natural(value.revision) && time(value.updated_at) &&
        (value.kind !== "file" || hash(value.sha256) && natural(value.size)))) throw new Failure("invalid_response");
      part.forEach((item, index) => { item.server = found[index]; });
    }
  }
  const notes = {
    bridge_unavailable: "Les conflits de ce PC ne sont pas affichés : le client MySyncFiles ne répond pas ou doit être mis à jour.",
    conflicts_unavailable: "Les conflits de ce PC ne sont pas affichés : le client MySyncFiles doit être mis à jour.",
    files_read_disabled: "Les conflits de ce PC ne sont pas affichés : la lecture web n’est pas autorisée sur cet appareil.",
    sync_in_progress: "Synchronisation en cours sur ce PC. Ses conflits s’afficheront dans un instant.",
  };
  async function refresh() {
    if (resolving) return;
    listing?.abort(); clearTimeout(retry);
    const controller = new AbortController(); listing = controller;
    const {signal} = controller;
    loaded = Date.now();
    if (page()) {
      $("conflicts-table").setAttribute("aria-busy", "true");
      if (!$("conflicts-rows").childElementCount) $("conflicts-lead").textContent = "Recherche des conflits…";
    }
    try {
      const web = await request("/v1/web/conflicts", {signal, limit: 12 * 1024 * 1024});
      let local, note = "", again = false;
      try { local = await bridge({action: "list"}, signal, 12 * 1024 * 1024); }
      catch (error) {
        if (signal.aborted || ["session_expired", "authentication_refused"].includes(error.code)) throw error;
        again = ["sync_in_progress", "conflicts_busy", "ticket_used"].includes(error.code) && ++attempts < 6;
        note = notes[error.code] || (again ? notes.sync_in_progress : "Les conflits de ce PC sont temporairement indisponibles. Actualisez la page pour réessayer.");
      }
      const list = [...entries(web, "web"), ...local ? entries(local, "local") : []];
      const compare = page();
      if (compare) await compareWithServer(list, signal);
      if (signal.aborted) return;
      compared = compare;
      if (local) attempts = 0;
      // A busy client says nothing about its conflicts: keep the known ones.
      if (again) list.push(...items.filter(item => item.source === "local"));
      items = list.sort((a, b) => b.modified_at - a.modified_at || (a.key < b.key ? -1 : 1));
      badge();
      if (!compare) { if (again) retry = setTimeout(refresh, 5000); return; }
      if (!web.complete || local && !local.complete) note = `${note} La liste est limitée : résolvez ces conflits pour afficher les suivants.`.trim();
      $("conflicts-note").textContent = note; $("conflicts-note").hidden = !note;
      $("conflicts-message").hidden = true;
      if (again) retry = setTimeout(refresh, 3000);
      await render();
    } catch (error) {
      if (signal.aborted) return;
      if (["session_expired", "authentication_refused"].includes(error.code)) { expired(); return; }
      if (!page()) return;
      $("conflicts-lead").textContent = items.length ? summary() : "Liste indisponible";
      $("conflicts-message").textContent = "Impossible de charger les conflits. Réessayez avec le bouton d’actualisation en haut de la page.";
      $("conflicts-message").hidden = false;
    } finally {
      if (listing === controller) { listing = undefined; $("conflicts-table").setAttribute("aria-busy", "false"); }
    }
  }
  function badge() {
    $("conflicts-nav").hidden = !items.length;
    $("conflicts-count").textContent = items.length;
  }
  function summary() {
    if (!items.length) return "";
    return items.length === 1 ? "1 fichier a été modifié à deux endroits. La version du serveur est en place ; l’autre a été mise de côté." :
      `${items.length} fichiers ont été modifiés à deux endroits. La version du serveur est en place ; l’autre a été mise de côté.`;
  }
  const visible = () => items.filter(item => item.path.toLocaleLowerCase("fr").includes(filter.toLocaleLowerCase("fr")));
  const origin = item => item.source === "web" ? "Éditeur web" : "Ce PC";
  const displayName = item => `${basename(item.path)}${item.truncated ? "…" : ""}`;
  function element(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  }
  function render() {
    const list = visible(), focused = $("conflicts-rows").contains(document.activeElement) && document.activeElement.dataset.key;
    $("conflicts-lead").textContent = summary();
    $("conflicts-table").hidden = !list.length;
    $("conflicts-empty").hidden = Boolean(list.length);
    $("conflicts-empty-title").textContent = items.length ? "Aucun résultat" : "Aucun conflit";
    $("conflicts-empty-description").textContent = items.length ? "Essayez un autre nom ou un autre chemin de fichier." : "Aucune version n’attend votre choix.";
    $("conflicts-rows").replaceChildren(...list.map(item => {
      const row = element("tr"), nameCell = element("td"), originCell = element("td"), dateCell = element("td");
      const button = element("button", "entry-button"); button.type = "button"; button.title = item.path; button.dataset.key = item.key;
      const text = element("span", "entry-text"), slash = item.path.lastIndexOf("/");
      text.append(element("span", "entry-name", displayName(item)), element("span", "entry-path", slash < 0 ? "Tous les fichiers" : item.path.slice(0, slash)),
        element("span", "conflict-brief", `${origin(item)} · ${shortDay(item.modified_at)}, ${hour(item.modified_at)}`));
      button.append(icon(kindIcon({path: item.path}), `file-icon ${kindIcon({path: item.path})}`), text);
      row.addEventListener("click", () => select(item));
      nameCell.append(button);
      const label = element("span", "conflict-origin"); label.append(icon(item.source === "web" ? "code" : "laptop"), origin(item)); originCell.append(label);
      const date = element("time", "modified-time"); date.dateTime = new Date(item.modified_at * 1000).toISOString();
      date.append(element("span", "", day(item.modified_at)), " ", element("span", "modified-hour", hour(item.modified_at))); dateCell.append(date);
      row.append(nameCell, originCell, dateCell);
      return row;
    }));
    const current = selected && items.find(item => item.key === selected.key);
    const same = current && unchanged(current, selected);
    if (selected && !current) deselect();
    let shown;
    if (current && !same) shown = select(current, false);
    else if (current) { selected = current; mark(); }
    else if (list.length && !closed && !narrow.matches) shown = select(list[0], false);
    if (focused) [...$("conflicts-rows").querySelectorAll("button")].find(button => button.dataset.key === focused)?.focus({preventScroll: true});
    return shown;
  }
  function mark() {
    for (const button of $("conflicts-rows").querySelectorAll("button")) {
      const current = button.dataset.key === selected?.key;
      button.closest("tr").classList.toggle("selected", current);
      if (current) button.setAttribute("aria-current", "true"); else button.removeAttribute("aria-current");
    }
  }
  function layout() {
    const panel = !$("conflict-panel").hidden, comparing = !$("conflict-compare").hidden;
    $("conflicts-page").classList.toggle("comparing", comparing);
    $("conflicts-list").inert = panel && narrow.matches;
    $("conflict-dismiss").hidden = !(panel && narrow.matches);
  }
  function deselect(focus = false) {
    const key = selected?.key;
    reading?.abort(); reading = undefined; selected = undefined;
    $("conflict-panel").hidden = true; $("conflict-compare").hidden = true;
    for (const id of ["conflict-name", "conflict-path", "compare-name", "compare-path"]) $(id).textContent = "";
    $("compare-lines").replaceChildren();
    mark(); layout();
    if (focus) ([...$("conflicts-rows").querySelectorAll("button")].find(button => button.dataset.key === key) || $("conflicts-title")).focus();
  }
  const unchanged = (a, b) => a.version === b.version && a.server?.kind === b.server?.kind && a.server?.revision === b.server?.revision;
  const canKeepMine = item => !item.truncated && !item.directory && ["file", "absent"].includes(item.server?.kind);
  const mineLabel = item => item.server?.kind === "absent" ? "Restaurer ma version" : "Garder ma version";
  const labels = item => ({keep_both: "Conserver les deux", keep_server: "Garder la version du serveur", keep_mine: mineLabel(item)});
  function failure(message = "", help = false) {
    for (const root of [$("conflict-panel"), $("conflict-compare")]) {
      root.querySelector(".conflict-error").textContent = message;
      root.querySelector(".conflict-error").hidden = !message;
      root.querySelector(".conflict-help").hidden = !help;
    }
  }
  function busy(value) {
    for (const control of document.querySelectorAll("#conflict-panel input, #conflict-confirm, #conflict-compare .conflict-actions button"))
      control.disabled = value || control.dataset.unavailable === "true";
  }
  // Both versions are compared when they are text, whatever their extension.
  // Any other pair only shows its size and date.
  async function select(item, focus = true) {
    if (resolving) return;
    if (selected?.key === item.key && unchanged(selected, item) && !reading && (!$("conflict-panel").hidden || !$("conflict-compare").hidden)) {
      if (focus && !$("conflict-panel").hidden) $("conflict-panel").focus({preventScroll: true});
      return;
    }
    reading?.abort();
    const controller = new AbortController(); reading = controller;
    const {signal} = controller;
    selected = item; closed = false; mark(); failure();
    $("conflicts-page").setAttribute("aria-busy", "true");
    let texts, notice = "";
    try {
      if (item.server?.kind === "file" && item.size <= textLimit && item.server.size <= textLimit) texts = await Promise.all([serverText(item, signal), myText(item, signal)]);
    } catch (error) {
      if (signal.aborted) return;
      if (["session_expired", "authentication_refused"].includes(error.code)) { expired(); return; }
      if (["conflict_changed", "revision_changed"].includes(error.code)) notice = "Une version a changé depuis l’affichage. Actualisez la page avant de choisir.";
      else notice = "Le contenu n’a pas pu être comparé. Vous pouvez tout de même choisir.";
    } finally { if (reading === controller) { reading = undefined; $("conflicts-page").setAttribute("aria-busy", "false"); } }
    if (signal.aborted) return;
    if (texts?.every(text => text !== null)) compare(item, ...texts); else describe(item);
    failure(notice); busy(false); layout();
    if (focus) $(texts?.every(text => text !== null) ? "conflict-compare" : "conflict-panel").focus({preventScroll: true});
  }
  async function serverText(item, signal) {
    const {revision, sha256, size: length} = item.server;
    const query = new URLSearchParams({path: item.path, revision: String(revision), offset: "0"});
    const data = await request(`/v1/web/files/chunk?${query}`, {signal, raw: true, limit: textLimit});
    const digest = [...new Uint8Array(await crypto.subtle.digest("SHA-256", data))].map(byte => byte.toString(16).padStart(2, "0")).join("");
    if (data.length !== length || digest !== sha256) throw new Failure("invalid_response");
    if (data.includes(0)) return null;
    try { return new TextDecoder("utf-8", {fatal: true, ignoreBOM: true}).decode(data); } catch (_) { return null; }
  }
  async function myText(item, signal) {
    // JSON may need six bytes for one control character.
    const limit = 6 * textLimit + 4096;
    const value = item.source === "web" ? await request(`/v1/web/conflicts/${item.id}`, {signal, limit}) : await bridge({action: "read", id: item.id}, signal, limit);
    if (value.id !== item.id || value.text !== null && typeof value.text !== "string") throw new Failure("invalid_response");
    if (value.version !== item.version) throw new Failure("conflict_changed");
    return value.text;
  }
  const copyHint = item => item.copy_path ? `Ma version sera ajoutée : ${basename(item.copy_path)}` : "Aucun nom n’est disponible à cet emplacement";
  function describe(item) {
    const {server} = item;
    $("conflict-compare").hidden = true; $("compare-lines").replaceChildren();
    $("conflict-name").textContent = displayName(item);
    $("conflict-path").textContent = `${item.path}${item.truncated ? "…" : ""}`;
    $("conflict-server-date").textContent = server?.kind === "file" ? moment(server.updated_at) : server?.kind === "absent" ? "Fichier supprimé" : item.directory ? "Remplacé par un fichier" : server ? "Autre élément à ce nom" : "Non identifiée";
    $("conflict-server-size").textContent = server?.kind === "file" ? `${size(server.size)} · révision ${server.revision}` : "—";
    $("conflict-mine-title").textContent = item.source === "web" ? "Éditeur web" : "Sur ce PC";
    $("conflict-mine-date").textContent = moment(item.modified_at);
    $("conflict-mine-size").textContent = `${size(item.size)} · mise de côté`;
    $("conflict-remark").textContent = item.truncated ? "Le nom d’origine était trop long pour être conservé en entier. Cette version peut être ajoutée ou supprimée, mais pas remise à sa place." :
      item.directory ? "Ce fichier appartenait à un dossier remplacé par un fichier du même nom. Il peut être ajouté dans un nouveau dossier." :
      server && !["file", "absent"].includes(server.kind) ? "Un autre fichier ou dossier occupe ce chemin sur le serveur." : "";
    $("conflict-remark").hidden = !$("conflict-remark").textContent;
    const states = {keep_both: Boolean(item.copy_path), keep_server: true, keep_mine: canKeepMine(item)};
    $("conflict-both-hint").textContent = copyHint(item);
    $("conflict-server-hint").textContent = server?.kind === "absent" ? "Le fichier restera supprimé, et la version mise de côté le sera aussi" : "La version mise de côté sera supprimée";
    $("conflict-mine-label").textContent = mineLabel(item);
    $("conflict-mine-hint").textContent = !canKeepMine(item) ? "Indisponible pour cette version" : server.kind === "absent" ? "Elle reviendra sur tous les appareils" : "Elle remplacera celle du serveur sur tous les appareils";
    for (const input of $("conflict-panel").querySelectorAll("input")) {
      input.dataset.unavailable = String(!states[input.value]);
      input.checked = input.value === (item.copy_path ? "keep_both" : "keep_server");
    }
    confirmLabel();
    $("conflict-panel").hidden = false;
    $("conflict-panel").querySelector(".details-content").scrollTop = 0;
  }
  const choice = () => $("conflict-panel").querySelector("input:checked").value;
  function confirmLabel() { $("conflict-confirm").textContent = labels(selected)[choice()]; }
  // Myers' algorithm on interned lines. It gives up beyond a fixed amount of
  // work and then reports the differing middle as a single change.
  function lineDiff(left, right) {
    const ids = new Map(), intern = line => { if (!ids.has(line)) ids.set(line, ids.size); return ids.get(line); };
    const a = Int32Array.from(left, intern), b = Int32Array.from(right, intern);
    let start = 0, endA = a.length, endB = b.length;
    while (start < endA && start < endB && a[start] === b[start]) start++;
    while (endA > start && endB > start && a[endA - 1] === b[endB - 1]) { endA--; endB--; }
    const n = endA - start, m = endB - start, limit = Math.min(n + m, 1000), pairs = [];
    let work = 4000000, found = -1;
    const reach = new Int32Array(2 * limit + 3), trace = [], middle = limit + 1;
    for (let depth = 0; depth <= limit && found < 0 && work > 0; depth++) {
      trace.push(reach.slice(middle - depth - 1, middle + depth + 2));
      for (let k = -depth; k <= depth; k += 2) {
        let x = k === -depth || k !== depth && reach[middle + k - 1] < reach[middle + k + 1] ? reach[middle + k + 1] : reach[middle + k - 1] + 1;
        let y = x - k;
        while (x < n && y < m && a[start + x] === b[start + y]) { x++; y++; work--; }
        reach[middle + k] = x; work--;
        if (x >= n && y >= m) { found = depth; break; }
      }
    }
    for (let depth = found, x = n, y = m; depth >= 0; depth--) {
      const row = trace[depth], at = k => row[k + depth + 1], k = x - y;
      const previous = k === -depth || k !== depth && at(k - 1) < at(k + 1) ? k + 1 : k - 1;
      const fromX = depth ? at(previous) : 0, fromY = depth ? fromX - previous : 0;
      while (x > fromX && y > fromY) { x--; y--; pairs.push([start + x, start + y]); }
      x = fromX; y = fromY;
    }
    pairs.reverse();
    const rows = [], changes = (toA, toB) => {
      if (i === toA && j === toB) return;
      count++;
      while (i < toA || j < toB) rows.push([i < toA ? i++ : null, j < toB ? j++ : null, true]);
    };
    let i = 0, j = 0, count = 0;
    while (i < start) rows.push([i++, j++, false]);
    for (const [x, y] of pairs) { changes(x, y); rows.push([i++, j++, false]); }
    changes(endA, endB);
    while (i < a.length) rows.push([i++, j++, false]);
    return {rows, count};
  }
  function compare(item, serverValue, mineValue) {
    const left = serverValue.split("\n"), right = mineValue.split("\n");
    // A final newline is not one more line, unless only one version has it.
    if (!left.at(-1) && !right.at(-1)) { left.pop(); right.pop(); }
    const {rows, count} = lineDiff(left, right);
    $("conflict-panel").hidden = true;
    $("compare-name").textContent = displayName(item);
    $("compare-path").textContent = `${item.path} · ${count ? plural(count, "différence") : "contenu identique"}`;
    $("compare-server").textContent = `${moment(item.server.updated_at)} · révision ${item.server.revision} · en place`;
    $("compare-mine").textContent = `${moment(item.modified_at)} · ${item.source === "web" ? "éditeur web" : "ce PC"} · mise de côté`;
    $("compare-hint").textContent = item.copy_path ? `Conserver les deux ajoutera ${basename(item.copy_path)}.` : copyHint(item);
    for (const button of $("conflict-compare").querySelectorAll("[data-resolution]"))
      button.dataset.unavailable = String(button.dataset.resolution === "keep_both" && !item.copy_path);
    const lines = document.createDocumentFragment();
    const cell = (index, source, changed, kind) => {
      if (index === null) return element("div", "line line-none");
      const node = element("div", `line${changed ? ` line-${kind}` : ""}`), text = element("span", "line-text");
      node.append(element("span", "line-number", index + 1));
      if (changed) text.append(element("span", "sr-only", kind === "removed" ? "Serveur : " : "Ma version : "));
      // A line ending alone can differ: keep it visible.
      text.append(changed && source[index].endsWith("\r") ? `${source[index].slice(0, -1)}␍` : source[index]);
      node.append(text); return node;
    };
    // Only the surroundings of each change are shown in very long files.
    const fold = rows.length > shownRows, near = new Uint8Array(rows.length);
    if (fold) rows.forEach((row, index) => { if (row[2]) near.fill(1, Math.max(0, index - 3), index + 4); });
    let shown = 0, hidden = 0;
    const folded = () => { if (hidden) lines.append(element("div", "line-fold", `${plural(hidden, "ligne")} identique${hidden === 1 ? "" : "s"}`)); hidden = 0; };
    for (const [index, [a, b, changed]] of rows.entries()) {
      if (fold && !near[index]) { hidden++; continue; }
      folded();
      if (shown++ === shownRows) { lines.append(element("div", "line-fold", "Comparaison trop longue : la suite n’est pas affichée.")); break; }
      const row = element("div", `line-row${changed ? " changed" : ""}`);
      row.append(cell(a, left, changed, "removed"), cell(b, right, changed, "added")); lines.append(row);
    }
    folded();
    $("compare-lines").replaceChildren(lines);
    $("conflict-compare").hidden = false;
    $("compare-scroll").scrollTop = 0;
    // Bring the first change into view without moving the page itself.
    const change = $("compare-lines").querySelector(".changed");
    if (change) $("compare-scroll").scrollTop = Math.max(0, change.offsetTop - $("compare-scroll").offsetTop - 120);
  }
  const errors = {
    bridge_unavailable: "Le client MySyncFiles n’a pas confirmé l’opération. La liste a été actualisée.",
    conflict_changed: "La version mise de côté a changé ou n’existe plus. Vérifiez-la avant de choisir.",
    revision_changed: "Le fichier du serveur a changé. Vérifiez la nouvelle version avant de choisir.",
    local_changed: "Le fichier a changé sur ce PC depuis la dernière synchronisation. Rien n’a été remplacé ; réessayez après la synchronisation.",
    sync_pending: "Ce PC n’a pas encore reçu la version affichée du serveur. Réessayez dans un instant.",
    conflict_busy: "Une autre résolution est en cours pour ce conflit. Réessayez dans un instant.",
    sync_in_progress: "Une synchronisation est en cours sur ce PC. Réessayez dans un instant.",
    copy_unavailable: "Aucun nom n’est disponible à cet emplacement. Rien n’a été modifié.",
    path_conflict: "Un autre fichier ou dossier occupe ce chemin. Rien n’a été modifié.",
    original_unavailable: "Cette version ne peut pas être remise à sa place.",
    filesystem_unsupported: "Le système de fichiers de ce PC ne permet pas ce remplacement sans risque. Conservez les deux versions.",
    files_manage_disabled: "La gestion des fichiers n’est pas autorisée sur cet appareil.",
    files_read_disabled: "La lecture web doit aussi être autorisée sur cet appareil.",
    local_rejected: "Mettez à jour le client local pour résoudre les conflits.",
    files_manage_required: "L’autorisation de gestion a expiré. Réessayez.",
  };
  async function resolve(resolution) {
    const item = selected;
    if (!item || resolving || reading) return;
    const controller = new AbortController(); resolving = controller;
    const {signal} = controller;
    listing?.abort(); clearTimeout(retry);
    failure(); busy(true);
    $("conflicts-progress").textContent = "Vérification de l’autorisation de gestion…";
    let sent = false, code, value;
    try {
      await authorize(signal, "manage");
      if (signal.aborted) return;
      $("conflicts-progress").textContent = "Résolution en cours…";
      const operation = {action: "resolve", id: item.id, version: item.version, resolution, revision: item.server?.revision ?? 0, sha256: item.server?.sha256 ?? null};
      sent = true;
      value = item.source === "web" ? await request("/v1/web/conflicts/resolve", {signal, limit: 32768, ...json("POST", operation)}) : await bridge(operation, signal, 32768);
      if (value.path !== null && !path(value.path)) throw new Failure("invalid_response");
    } catch (error) {
      if (signal.aborted) return;
      if (["session_expired", "authentication_refused"].includes(error.code)) { expired(); return; }
      code = error.code || "unconfirmed";
    } finally {
      if (resolving === controller) { resolving = undefined; $("conflicts-progress").textContent = ""; busy(false); }
    }
    if (!code) {
      items = items.filter(other => other !== item);
      deselect(); badge(); render();
      toast(resolution === "keep_both" ? `Les deux versions sont conservées. Ma version : ${basename(value.path)}.` : resolution === "keep_server" ? "Version du serveur conservée." :
        item.source === "web" ? "Ma version est en place sur le serveur." : "Ma version est en place. Elle sera envoyée à la prochaine synchronisation.");
      await refresh();
      $("conflicts-title").focus({preventScroll: true});
      return;
    }
    const help = code === "files_manage_disabled";
    // Reload what changed first, then explain it next to the current versions.
    if (sent && !help) await refresh();
    if (selected?.key === item.key) {
      failure(errors[code] || (sent ? "Résolution non confirmée. La liste a été actualisée ; vérifiez-la avant de réessayer." : "Autorisation non confirmée. Vérifiez le client local et réessayez."), help);
    } else toast(errors[code] || "Résolution non confirmée. Vérifiez la liste.");
  }
  $("conflict-form").addEventListener("change", confirmLabel);
  $("conflict-form").addEventListener("submit", event => { event.preventDefault(); resolve(choice()); });
  $("conflict-compare").addEventListener("click", event => {
    const resolution = event.target.closest("[data-resolution]")?.dataset.resolution;
    if (resolution) resolve(resolution);
  });
  for (const id of ["conflict-close", "conflict-dismiss", "compare-back"]) $(id).addEventListener("click", () => { if (!resolving) { closed = true; deselect(true); } });
  document.addEventListener("keydown", event => {
    if (event.key === "Escape" && !event.defaultPrevented && page() && selected && !resolving) { closed = true; deselect(true); event.preventDefault(); }
  });
  addEventListener("resize", layout);
  return {
    refresh: () => { attempts = 0; return refresh(); },
    // Another application may have changed the lists while this tab was hidden.
    revisit: () => { if (Date.now() - loaded > 30000) { attempts = 0; refresh(); } },
    filter: value => { filter = value.trim(); if (compared) render(); },
    lock() {
      listing?.abort(); resolving?.abort(); resolving = undefined; clearTimeout(retry);
      items = []; filter = ""; attempts = 0; loaded = 0; compared = false;
      badge();
      deselect(); failure();
      $("conflicts-rows").replaceChildren(); $("conflicts-lead").textContent = ""; $("conflicts-progress").textContent = "";
      $("conflicts-table").hidden = true; $("conflicts-empty").hidden = true; $("conflicts-note").hidden = true; $("conflicts-message").hidden = true;
      $("conflicts-page").hidden = true;
    },
  };
};
