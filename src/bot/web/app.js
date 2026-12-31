"use strict";

// No browser persistence: the owner credential and rendered data live only in this tab.
const $ = (id) => document.getElementById(id);
let token = "";
let roster = { bots: [], groups: [], folders: [] };
let decisionRows = [];
let current = { view: "home" };
let revision = 0;
let loginEpoch = 0;
const pendingIds = new Map();
const array = (v) => (Array.isArray(v) ? v : []);
const string = (v) => (v == null ? "" : typeof v === "string" ? v : String(v));
const jsonText = (v) =>
  typeof v === "string" ? v : JSON.stringify(v, null, 2);
const endpoint = (kind, id) => `/api/${kind}/${encodeURIComponent(id)}`;
function el(tag, cls, content) {
  const n = document.createElement(tag);
  if (cls) n.className = cls;
  if (content != null) n.textContent = string(content);
  return n;
}
function add(node, ...children) {
  for (const child of children) if (child) node.append(child);
  return node;
}
function button(text, cls, fn) {
  const n = el("button", cls, text);
  n.type = "button";
  n.addEventListener("click", fn);
  return n;
}
function info(text) {
  return el("p", "row-sub", text);
}
function empty(text) {
  return el("div", "empty", text);
}
function date(secs) {
  const n = Number(secs);
  if (!Number.isFinite(n) || n <= 0) return "—";
  try {
    return new Intl.DateTimeFormat("fr-FR", {
      dateStyle: "short",
      timeStyle: "short",
    }).format(new Date(n * 1000));
  } catch {
    return "—";
  }
}
function label(status) {
  return (
    {
      new: "À démarrer",
      unavailable: "Indisponible",
      pending: "En attente",
      waiting: "À distribuer",
      queued: "En file",
      running: "En cours",
      succeeded: "Réussi",
      failed: "Échec",
      interrupted: "Interrompu",
      done: "Terminé",
      todo: "À faire",
      paused: "En pause",
      idle: "Disponible",
      ready: "Disponible",
      waiting_for_user: "À décider",
      waiting_external: "Attente externe",
      pending_confirmation: "À confirmer",
      delivered: "Livré",
      skipped: "Ignoré",
      busy: "Occupé",
      accepted: "Accepté",
      unknown: "État inconnu",
      active: "Actif",
      archived: "Archivé",
    }[status] ||
    string(status) ||
    "Inconnu"
  );
}
function badge(status) {
  const type = ["succeeded", "done", "ready", "delivered"].includes(status)
    ? "good"
    : ["failed", "interrupted", "unavailable"].includes(status)
      ? "bad"
      : [
            "paused",
            "pending_confirmation",
            "waiting_for_user",
            "waiting_external",
            "unknown",
          ].includes(status)
        ? "warn"
        : ["running", "busy", "pending", "queued", "accepted"].includes(status)
          ? "info"
          : "";
  return el("span", `badge ${type}`, label(status));
}
function avatar(name, group = false) {
  return el(
    "span",
    `avatar${group ? " group" : ""}`,
    string(name).slice(0, 2).toUpperCase() || "BT",
  );
}
function notice(text, error = false) {
  const n = $("notification");
  n.hidden = !text;
  n.textContent = text;
  n.className = `notice${error ? " error" : ""}`;
}
function clearUi() {
  revision++;
  loginEpoch++;
  token = "";
  roster = { bots: [], groups: [], folders: [] };
  decisionRows = [];
  current = { view: "home" };
  pendingIds.clear();
  $("page").replaceChildren();
  $("roster-nav").replaceChildren();
  $("modal-content").replaceChildren();
  if ($("modal").open) $("modal").close();
  $("shell").hidden = true;
  $("login").hidden = false;
  $("token").value = "";
  $("nav-count").hidden = true;
  $("search-input").value = "";
  notice("");
}
async function api(path, body) {
  const epoch = loginEpoch;
  const options = {
    headers: { Authorization: `Bearer ${token}`, Accept: "application/json" },
    cache: "no-store",
    credentials: "omit",
    redirect: "error",
  };
  if (body !== undefined) {
    options.method = "POST";
    options.headers["Content-Type"] = "application/json";
    options.body = JSON.stringify(body);
  }
  const response = await fetch(path, options);
  if (epoch !== loginEpoch) throw new Error("Session fermée.");
  let value;
  try {
    value = await response.json();
  } catch {
    value = {};
  }
  if (response.status === 401) {
    clearUi();
    $("login-error").textContent = "Jeton invalide ou session expirée.";
    $("login-error").hidden = false;
    throw new Error("Jeton invalide ou session expirée.");
  }
  if (!response.ok)
    throw new Error(string(value.error) || `Erreur HTTP ${response.status}`);
  return value;
}
function taskCount() {
  return decisionRows.reduce(
    (n, r) =>
      n +
      array(r.questions).length +
      array(r.automation_proposals).length +
      array(r.memory_proposals).length +
      array(r.native_permissions).length,
    0,
  );
}
async function loadRoster() {
  const r = await api("/api/roster");
  roster = {
    bots: array(r.bots),
    groups: array(r.groups),
    folders: array(r.folders),
  };
  renderSidebar();
}
async function loadDecisions() {
  const d = await api("/api/decisions");
  decisionRows = array(d.decisions);
  $("nav-count").textContent = String(taskCount());
  $("nav-count").hidden = taskCount() === 0;
}
function setBusy(form, busy) {
  for (const b of form.querySelectorAll('button[type="submit"]'))
    b.disabled = busy;
  form.setAttribute("aria-busy", String(busy));
}
$("login-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const f = e.currentTarget;
  setBusy(f, true);
  $("login-error").hidden = true;
  token = $("token").value.trim();
  try {
    await loadRoster();
    await loadDecisions();
    $("login").hidden = true;
    $("shell").hidden = false;
    $("token").value = "";
    await navigate({ view: "home" });
  } catch (err) {
    if ($("login").hidden === false) {
      $("login-error").textContent = err.message;
      $("login-error").hidden = false;
      token = "";
    }
  } finally {
    setBusy(f, false);
  }
});
$("logout").addEventListener("click", () => {
  clearUi();
  $("login-error").hidden = true;
  $("token").focus();
});
function mobile(open) {
  $("sidebar").classList.toggle("open", open);
  $("mobile-shade").hidden = !open;
  $("open-menu").setAttribute("aria-expanded", String(open));
  if (open) $("close-menu").focus();
}
$("open-menu").addEventListener("click", () => mobile(true));
$("close-menu").addEventListener("click", () => {
  mobile(false);
  $("open-menu").focus();
});
$("mobile-shade").addEventListener("click", () => {
  mobile(false);
  $("open-menu").focus();
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && $("sidebar").classList.contains("open")) {
    mobile(false);
    $("open-menu").focus();
  }
});
function titleFor(v) {
  if (v.view === "bot")
    return roster.bots.find((b) => b.id === v.id)?.name || v.id;
  if (v.view === "group")
    return roster.groups.find((g) => g.id === v.id)?.name || v.id;
  return v.view === "decisions"
    ? "Décisions"
    : v.view === "search"
      ? "Recherche"
      : "Vue d’ensemble";
}
function renderSidebar() {
  const host = $("roster-nav");
  host.replaceChildren();
  for (const n of document.querySelectorAll(".main-nav [data-view]")) {
    const active = n.dataset.view === current.view;
    n.classList.toggle("active", active);
    if (active) n.setAttribute("aria-current", "page");
    else n.removeAttribute("aria-current");
  }
  const entries = [
    ...roster.bots.map((b) => ({ ...b, kind: "bot" })),
    ...roster.groups.map((g) => ({ ...g, kind: "group" })),
  ];
  const group = (title, rows) => {
    if (!rows.length) return;
    const s = el("section", "nav-section");
    s.append(el("h2", "section-title", title));
    for (const row of rows) {
      const active = current.view === row.kind && current.id === row.id;
      const n = button("", `roster-row${active ? " active" : ""}`, () =>
        navigate({ view: row.kind, id: row.id }),
      );
      if (active) n.setAttribute("aria-current", "page");
      add(
        n,
        avatar(row.name || row.id, row.kind === "group"),
        el("span", "row-name", row.name || row.id),
      );
      if (row.kind === "bot") {
        const state = row.paused
          ? "paused"
          : ["running", "interrupted", "unavailable"].includes(row.status)
            ? row.status
            : "idle";
        const dot = el("span", `roster-state ${state}`);
        dot.title = label(row.paused ? "paused" : row.status);
        dot.setAttribute(
          "aria-label",
          row.paused ? "En pause" : label(row.status),
        );
        n.append(dot);
      }
      s.append(n);
    }
    host.append(s);
  };
  group(
    "Favoris",
    entries.filter((r) => r.favorite),
  );
  const folders = [
    ...new Set([
      ...roster.folders,
      ...entries.map((r) => r.folder).filter(Boolean),
    ]),
  ];
  for (const f of folders)
    group(
      f,
      entries.filter((r) => r.folder === f),
    );
  group(
    "Bots",
    entries.filter((r) => !r.folder && r.kind === "bot"),
  );
  group(
    "Groupes",
    entries.filter((r) => !r.folder && r.kind === "group"),
  );
  if (!entries.length)
    host.append(info("Aucun bot enregistré. Ajoutez vos bots avec la CLI."));
}
function pageHead(kicker, title, description, actions) {
  const row = el("div", "page-head");
  const body = el("div");
  add(body, el("p", "eyebrow", kicker), el("h1", null, title));
  if (description) body.append(el("p", null, description));
  add(row, body, actions);
  return row;
}
function section(title, contents) {
  const card = el("section", "card section");
  add(card, el("div", "section-heading", title), contents);
  return card;
}
function stat(title, value, sub) {
  const n = el("div", "card stat");
  add(n, el("p", "label", title), el("p", "value", value), el("p", "sub", sub));
  return n;
}
function go(view) {
  return () => navigate(view);
}
function favoriteControl(entry, kind) {
  return button(
    entry.favorite ? "Retirer des favoris" : "Ajouter aux favoris",
    "secondary",
    async (e) => {
      const b = e.currentTarget;
      b.disabled = true;
      const epoch = loginEpoch;
      try {
        await api("/api/roster/presentation", {
          kind,
          id: entry.id,
          favorite: !entry.favorite,
        });
        if (epoch !== loginEpoch) return;
        await loadRoster();
        await navigate(current);
      } catch (err) {
        notice(err.message, true);
      } finally {
        b.disabled = false;
      }
    },
  );
}
function folderControl(entry, kind) {
  return button("Dossier", "secondary", () => {
    const form = el("form", "modal-form");
    const text = el("label", null, "Dossier de rangement");
    text.htmlFor = "folder-field";
    const field = el("input");
    field.id = "folder-field";
    field.maxLength = 80;
    field.value = entry.folder || "";
    field.placeholder = "Vide = aucun dossier";
    const submit = el("button", "primary", "Enregistrer");
    submit.type = "submit";
    const err = el("p", "error");
    err.setAttribute("role", "alert");
    add(
      form,
      text,
      field,
      info("Un dossier permet de regrouper vos bots et groupes."),
      err,
      submit,
    );
    openModal("Ranger " + (entry.name || entry.id), form);
    form.addEventListener("submit", async (e) => {
      e.preventDefault();
      setBusy(form, true);
      try {
        await api("/api/roster/presentation", {
          kind,
          id: entry.id,
          folder: field.value.trim() || null,
        });
        $("modal").close();
        await loadRoster();
        await navigate(current);
      } catch (error) {
        err.textContent = error.message;
      } finally {
        setBusy(form, false);
      }
    });
  });
}
function entityActions(entry, kind) {
  return add(
    el("div", "actions"),
    favoriteControl(entry, kind),
    folderControl(entry, kind),
  );
}
function botCard(entry, kind) {
  const card = el("article", "card bot-card");
  const head = add(
    el("div", "card-title"),
    avatar(entry.name || entry.id, kind === "group"),
    el("h3", null, entry.name || entry.id),
  );
  if (kind === "bot")
    head.append(badge(entry.paused ? "paused" : entry.status || "idle"));
  else head.append(el("span", "badge", `${array(entry.members).length} bots`));
  const desc = el(
    "p",
    "description",
    kind === "bot"
      ? entry.mission || "Aucune mission définie."
      : array(entry.members)
          .map((m) => m.bot || m)
          .join(" · "),
  );
  const action = button(
    kind === "bot" ? "Ouvrir le bot →" : "Ouvrir le groupe →",
    "text-button",
    go({ view: kind, id: entry.id }),
  );
  add(
    card,
    head,
    desc,
    entry.error ? el("p", "error small", entry.error) : null,
    add(el("div", "actions"), action),
  );
  return card;
}
function newGroup() {
  const trigger = button("Nouveau groupe", "secondary", () => {
    const form = el("form", "modal-form");
    const nameLabel = el("label", null, "Identifiant du groupe");
    nameLabel.htmlFor = "group-create-name";
    const name = el("input");
    name.id = "group-create-name";
    name.required = true;
    name.pattern = "[A-Za-z0-9_-]{1,60}";
    name.maxLength = 60;
    name.placeholder = "equipe-technique";
    const choices = el("fieldset", "card recipients");
    choices.append(el("legend", null, "Membres (2 à 8 bots)"));
    const members = el("div", "checkbox-row");
    for (const bot of roster.bots) {
      const checkbox = el("input");
      checkbox.type = "checkbox";
      checkbox.value = bot.id;
      members.append(
        add(el("label"), checkbox, el("span", null, bot.name || bot.id)),
      );
    }
    choices.append(members);
    const err = el("p", "error");
    err.setAttribute("role", "alert");
    const submit = el("button", "primary", "Créer le groupe");
    submit.type = "submit";
    add(
      form,
      nameLabel,
      name,
      choices,
      info(
        "La composition est fixée à la création. Chaque message pourra être adressé à une partie ou à tous les membres.",
      ),
      err,
      submit,
    );
    openModal("Nouveau groupe", form);
    form.addEventListener("submit", async (e) => {
      e.preventDefault();
      const selected = Array.from(
        members.querySelectorAll("input:checked"),
      ).map((i) => i.value);
      if (selected.length < 2 || selected.length > 8) {
        err.textContent = "Choisissez entre 2 et 8 bots.";
        return;
      }
      setBusy(form, true);
      err.textContent = "";
      try {
        await api("/api/group/create", {
          id: name.value.trim(),
          members: selected,
        });
        $("modal").close();
        await loadRoster();
        await navigate(
          { view: "group", id: name.value.trim() },
          { message: "Groupe créé." },
        );
      } catch (error) {
        err.textContent = error.message;
      } finally {
        setBusy(form, false);
      }
    });
  });
  trigger.disabled = roster.bots.length < 2;
  if (trigger.disabled)
    trigger.title = "Inscrivez au moins deux bots dans le registre.";
  return trigger;
}
function home() {
  const n = el("div");
  const stats = add(
    el("div", "stats"),
    stat(
      "Bots",
      roster.bots.length,
      `${roster.bots.filter((b) => b.paused).length} en pause`,
    ),
    stat("Groupes", roster.groups.length, "Conversations partagées"),
    stat("Décisions", taskCount(), "En attente de votre avis"),
  );
  add(
    n,
    pageHead(
      "CENTRE DE CONTRÔLE",
      "Vue d’ensemble",
      "Retrouvez vos agents persistants, leurs conversations et les décisions qui requièrent votre attention.",
      add(el("div", "actions"), newGroup()),
    ),
    stats,
  );
  const attention = el("section", "card section");
  add(
    attention,
    add(
      el("div", "card-head"),
      el("h2", null, "Boîte de décisions"),
      button(
        "Toutes les décisions →",
        "text-button",
        go({ view: "decisions" }),
      ),
    ),
    taskCount()
      ? el(
          "p",
          "muted",
          `${taskCount()} demande(s) à traiter. Les changements proposés restent en attente de votre validation.`,
        )
      : empty("Aucune décision à traiter."),
  );
  n.append(attention);
  const bots = add(
    el("div", "grid-cards"),
    ...roster.bots.map((b) => botCard(b, "bot")),
  );
  add(
    n,
    add(
      el("div", "section"),
      el("h2", "section-heading", "Vos bots"),
      roster.bots.length
        ? bots
        : empty("Aucun bot enregistré. Utilisez la CLI pour en ajouter."),
    ),
  );
  if (roster.groups.length)
    add(
      n,
      add(
        el("div", "section"),
        el("h2", "section-heading", "Vos groupes"),
        add(
          el("div", "grid-cards"),
          ...roster.groups.map((g) => botCard(g, "group")),
        ),
      ),
    );
  return n;
}
function requestId(key) {
  if (!pendingIds.has(key)) {
    if (!crypto.randomUUID)
      throw new Error("Ouvrez la console depuis une adresse locale sécurisée.");
    pendingIds.set(key, crypto.randomUUID());
  }
  return pendingIds.get(key);
}
function sendComposer(view, id, thread, recipients) {
  const f = el("form", "composer");
  const labelNode = el(
    "label",
    null,
    view === "group" ? "Message au groupe" : "Votre message",
  );
  labelNode.htmlFor = "composer-input";
  const input = el("textarea");
  input.id = "composer-input";
  input.placeholder = "Écrivez votre message…";
  input.required = true;
  input.maxLength = 16000;
  const send = el("button", "primary", "Envoyer →");
  send.type = "submit";
  const err = el("p", "error");
  err.setAttribute("role", "alert");
  add(
    f,
    labelNode,
    input,
    err,
    add(
      el("div", "composer-footer"),
      el(
        "p",
        "small muted",
        "Envoi dans la file persistante. Actualisez pour suivre la réponse.",
      ),
      send,
    ),
  );
  f.addEventListener("submit", async (e) => {
    e.preventDefault();
    const prompt = input.value.trim();
    if (!prompt) return;
    const selected = recipients ? recipients() : null;
    if (selected && !selected.length) {
      err.textContent = "Choisissez au moins un destinataire.";
      return;
    }
    const body =
      view === "bot" ? { thread, prompt } : { prompt, recipients: selected };
    const key = JSON.stringify([view, id, body]);
    setBusy(f, true);
    err.textContent = "";
    try {
      body.request_id = requestId(key);
      await api(`${endpoint(view, id)}/send`, body);
      pendingIds.delete(key);
      input.value = "";
      if (current.view === view && current.id === id)
        await navigate(
          { ...current, ...(view === "bot" ? { thread } : {}) },
          { message: "Message accepté dans la file." },
        );
    } catch (error) {
      err.textContent = error.message;
    } finally {
      setBusy(f, false);
    }
  });
  return f;
}
function message(author, text, status, time, owner = false) {
  const n = el("div", `message${owner ? " owner" : ""}`);
  const header = add(el("div", "message-head"), el("strong", null, author));
  if (status) header.append(badge(status));
  if (time) header.append(el("span", null, date(time)));
  add(
    n,
    header,
    el("p", "message-body", text || (status ? label(status) : "—")),
  );
  return n;
}
function newThread(id) {
  return button("Nouveau fil", "secondary", () => {
    const f = el("form", "modal-form");
    const l = el("label", null, "Nom du fil");
    l.htmlFor = "thread-name";
    const i = el("input");
    i.id = "thread-name";
    i.pattern = "[A-Za-z0-9_-]{1,60}";
    i.maxLength = 60;
    i.required = true;
    const s = el("button", "primary", "Créer");
    s.type = "submit";
    const err = el("p", "error");
    err.setAttribute("role", "alert");
    add(f, l, i, err, s);
    openModal("Nouveau fil", f);
    f.addEventListener("submit", async (e) => {
      e.preventDefault();
      setBusy(f, true);
      try {
        await api(`${endpoint("bot", id)}/new-thread`, {
          name: i.value.trim(),
        });
        $("modal").close();
        await navigate({ view: "bot", id, thread: i.value.trim() });
      } catch (error) {
        err.textContent = error.message;
      } finally {
        setBusy(f, false);
      }
    });
  });
}
function historyTable(history) {
  if (!history.length) return empty("Aucune exécution enregistrée.");
  const table = el("table", "data-table");
  const tr = el("tr");
  for (const h of ["Date", "Fil", "Déclencheur", "État"])
    tr.append(el("th", null, h));
  add(table, add(el("thead"), tr));
  const tb = el("tbody");
  for (const run of [...history]
    .sort((a, b) => (b.started_at_unix || 0) - (a.started_at_unix || 0))
    .slice(0, 60)) {
    add(
      tb,
      add(
        el("tr"),
        el("td", null, date(run.started_at_unix)),
        el("td", null, run.thread || "main"),
        el("td", null, run.trigger_name || run.trigger || run.mode),
        add(el("td"), badge(run.status)),
      ),
    );
  }
  return add(el("div", "table-wrap"), add(table, tb));
}
function itemsList(items, selected) {
  if (!items.length) return empty("Aucune tâche dans ce bot.");
  return add(
    el("div", "list"),
    ...items.slice(0, 100).map((i) => {
      const row = el("article", "list-row");
      if (selected === i.id) row.classList.add("selected-item");
      const body = add(
        el("div", "row-main"),
        el("div", "row-title", `#${i.id} · ${i.title}`),
        info(i.waiting?.reason || i.brief || i.notes || ""),
      );
      return add(
        row,
        body,
        badge(
          i.waiting
            ? i.waiting.kind === "question"
              ? "waiting_for_user"
              : "waiting_external"
            : i.state,
        ),
      );
    }),
  );
}
async function botView(v) {
  const data = await api(endpoint("bot", v.id) + (v.item == null ? "" : `?item=${encodeURIComponent(v.item)}`));
  const entry = roster.bots.find((b) => b.id === v.id) || { id: v.id };
  const threads = array(data.threads);
  const active = threads.filter((t) => !t.archived);
  const selected = threads.some((t) => t.name === v.thread)
    ? v.thread
    : active[0]?.name || threads[0]?.name || "main";
  const thread = threads.find((t) => t.name === selected);
  const n = el("div");
  const actions = entityActions(entry, "bot");
  actions.prepend(badge(entry.paused ? "paused" : entry.status || "idle"));
  add(
    n,
    pageHead(
      `BOT / ${string(entry.agent || "agent").toUpperCase()}`,
      entry.name || entry.id,
      entry.mission || "",
      actions,
    ),
  );
  const left = el("div");
  const chat = el("section", "card chat-card section");
  add(
    chat,
    add(
      el("div", "card-head"),
      el("h2", null, "Conversation"),
      newThread(v.id),
    ),
  );
  const select = el("select", "thread-select");
  select.id = "thread-select";
  for (const t of threads) {
    const o = el(
      "option",
      null,
      t.name + (t.group ? " (groupe)" : "") + (t.archived ? " (archivé)" : ""),
    );
    o.value = t.name;
    o.selected = t.name === selected;
    select.append(o);
  }
  if (!threads.length) {
    const o = el("option", null, "main");
    o.value = "main";
    select.append(o);
  }
  select.addEventListener("change", () =>
    navigate({ ...v, thread: select.value }),
  );
  const lbl = el("label", null, "Fil");
  lbl.htmlFor = select.id;
  chat.append(add(el("div", "thread-row"), lbl, select));
  if (thread?.session_id)
    chat.append(el("p", "mono muted", `Session native · ${thread.session_id}`));
  const messages = el("div", "message-list");
  messages.setAttribute("aria-label", "Messages de la file persistante");
  const rows = array(data.queue)
    .filter((r) => r.thread === selected)
    .sort((a, b) => (a.queued_at_unix || 0) - (b.queued_at_unix || 0));
  for (const row of rows) {
    messages.append(
      message("Vous", row.prompt, null, row.queued_at_unix, true),
      message(
        entry.name || entry.id,
        row.details,
        row.status,
        row.finished_at_unix,
      ),
    );
  }
  if (!rows.length && !array(data.results).some((r) => r.thread === selected))
    messages.append(empty("Aucun message enregistré dans la file de ce fil."));
  if (array(data.results).some((r) => r.thread === selected)) {
    for (const r of array(data.results).filter((r) => r.thread === selected))
      messages.append(
        message(
          `Automatisation · ${r.trigger || "Résultat"}`,
          r.response,
          "delivered",
          r.completed_at_unix,
        ),
      );
  }
  if (rows.some((r) => ["pending", "interrupted"].includes(r.status)))
    chat.append(
      button("Reprendre la file", "secondary", async (e) => {
        const b = e.currentTarget;
        b.disabled = true;
        try {
          await api(`${endpoint("bot", v.id)}/drain`, {});
          await navigate(
            { ...v, thread: selected },
            {
              message:
                "Reprise de la file demandée. Aucun message déjà commencé n’est rejoué automatiquement.",
            },
          );
        } catch (err) {
          notice(err.message, true);
        } finally {
          b.disabled = false;
        }
      }),
    );
  chat.append(
    messages,
    el(
      "p",
      "small muted",
      "La console affiche les messages persistants envoyés par Botinuum. Les transcripts des terminaux natifs restent dans leur moteur.",
    ),
  );
  if (thread?.archived)
    chat.append(
      empty(
        "Ce fil est archivé. Rouvrez-le depuis la CLI avant de lui envoyer un message.",
      ),
    );
  else if (thread?.group) {
    const group = roster.groups.find((g) =>
      array(g.members).some((m) => m.bot === v.id && m.thread === selected),
    );
    const groupNotice = el(
      "div",
      "notice",
      "Ce fil appartient à un groupe. Envoyez vos messages depuis la conversation du groupe pour conserver les destinataires et l’attribution des réponses.",
    );
    if (group)
      groupNotice.append(
        button(
          "Ouvrir le groupe",
          "secondary",
          go({ view: "group", id: group.id }),
        ),
      );
    chat.append(groupNotice);
  } else chat.append(sendComposer("bot", v.id, selected));
  add(
    left,
    chat,
    section(
      "Historique des exécutions",
      historyTable(
        array(data.history).filter((r) => (r.thread || "main") === selected),
      ),
    ),
  );
  const right = add(
    el("div"),
    section("Tâches", add(el("div"), data.selected_item_error ? el("p","error",`Tâche #${v.item} indisponible : ${data.selected_item_error}`) : null, itemsList(array(data.items), v.item))),
    add(
      el("section", "card"),
      el("h2", null, "Terminal natif"),
      info(
        "Les demandes de permissions interactives, les pièces jointes et le transcript complet restent traités dans Claude Code ou Codex.",
      ),
      el(
        "p",
        "mono",
        thread?.native_command ||
          "botinuum bot chat open --dir <bot> --thread " + selected,
      ),
    ),
  );
  return add(n, add(el("div", "detail-grid"), left, right));
}
async function groupView(v) {
  const data = await api(endpoint("group", v.id));
  const entry = roster.groups.find((g) => g.id === v.id) || { id: v.id };
  const n = el("div");
  add(
    n,
    pageHead(
      "GROUPE",
      entry.name || v.id,
      "Conversations partagées entre les bots explicitement sélectionnés.",
      entityActions(entry, "group"),
    ),
  );
  const members = array(data.members).length
    ? array(data.members)
    : array(entry.members);
  const chat = el("section", "card chat-card");
  chat.append(el("h2", null, "Conversation du groupe"));
  const list = el("div", "message-list");
  for (const t of array(data.turns)) {
    list.append(message("Vous", t.prompt, null, t.created_at_unix, true));
    for (const r of array(t.recipients)) {
      list.append(
        message(r.bot, r.details || r.error, r.status, t.created_at_unix),
      );
    }
    if (
      array(t.recipients).some((r) =>
        ["waiting", "unavailable", "queued"].includes(r.status),
      )
    )
      list.append(
        button("Reprendre la distribution", "secondary", async (e) => {
          const b = e.currentTarget;
          b.disabled = true;
          try {
            await api(`${endpoint("group", v.id)}/retry`, { request_id: t.id });
            await navigate(v, { message: "Reprise demandée. Les messages déjà réclamés ne sont pas rejoués." });
          } catch (err) {
            notice(err.message, true);
          } finally {
            b.disabled = false;
          }
        }),
      );
    if (array(t.recipients).some((r) => ["failed", "interrupted", "running"].includes(r.status)))
      list.append(info("Les tours échoués, interrompus ou déjà réclamés ne sont jamais rejoués automatiquement. Un tour affiché en cours peut avoir un résultat inconnu après un arrêt brutal ; vérifiez la file et le terminal natif."));
  }
  if (!list.children.length)
    list.append(empty("Aucun message dans ce groupe."));
  chat.append(list);
  const choices = el("fieldset", "card recipients");
  const legend = el("legend", null, "Destinataires de ce message");
  choices.append(legend);
  const c = el("div", "checkbox-row");
  for (const m of members) {
    const l = el("label");
    const i = el("input");
    i.type = "checkbox";
    i.value = m.bot || m;
    i.checked = true;
    add(l, i, el("span", null, m.bot || m));
    c.append(l);
  }
  choices.append(c);
  chat.append(choices);
  if (members.length)
    chat.append(
      sendComposer("group", v.id, null, () =>
        Array.from(c.querySelectorAll("input:checked")).map((i) => i.value),
      ),
    );
  else chat.append(empty("Aucun membre dans ce groupe."));
  const right = section(
    "Membres du groupe",
    add(
      el("div", "list"),
      ...members.map((m) =>
        add(
          el("div", "list-row"),
          avatar(m.bot || m),
          add(
            el("div", "row-main"),
            el("div", "row-title", m.bot || m),
            info(m.thread || ""),
          ),
        ),
      ),
    ),
  );
  return add(n, add(el("div", "detail-grid"), chat, right));
}
function openModal(title, content) {
  $("modal-title").textContent = title;
  $("modal-content").replaceChildren(content);
  if (!$("modal").open) $("modal").showModal();
}
function decisionLine(bot, row, type) {
  const n = el("article", "decision card");
  const title =
    type === "question"
      ? row.item_title || row.text || "Question"
      : type === "automation"
        ? row.name || "Automatisation"
        : "Entretien mémoire";
  const head = add(
    el("div", "decision-top"),
    el(
      "span",
      "badge info",
      `${bot} · ${type === "question" ? "Question" : type === "automation" ? "Automatisation" : "Mémoire"}`,
    ),
    badge(row.status || "pending_confirmation"),
  );
  add(n, head, el("h3", null, title));
  if (row.text || row.reason) n.append(el("p", null, row.text || row.reason));
  if (row.context) n.append(el("p", "context", row.context));
  const thread = row.thread || row.source_thread;
  if (thread) n.append(info("Fil : " + thread));
  const actions = add(
    el("div", "actions"),
    button("Examiner", "primary", () => previewDecision(bot, row, type)),
  );
  if (thread)
    actions.append(
      button("Voir le fil", "secondary", go({ view: "bot", id: bot, thread })),
    );
  n.append(actions);
  return n;
}
function nativePermissionLine(bot, row) {
  const engine = row.agent === "codex" ? "Codex" : "Claude Code";
  const thread = row.thread || "main";
  return add(
    el("article", "decision card"),
    el("span", "badge info", `${bot} · Autorisation native`),
    el("h3", null, row.tool),
    info(`${engine} · Fil ${thread}`),
    el("p", null, "Autorisez ou refusez dans le terminal natif ouvert."),
    add(
      el("div", "actions"),
      button("Voir le fil", "secondary", go({ view: "bot", id: bot, thread })),
    ),
  );
}
async function previewDecision(bot, row, type) {
  const f = el("div", "modal-form", "Chargement…");
  openModal("Examiner la décision", f);
  try {
    const p = await api("/api/decisions/preview", { bot, type, id: row.id });
    const form = el("form", "modal-form");
    if (!p.revision) {
      form.append(el("p", "error", "Aucune révision confirmable disponible."));
      $("modal-content").replaceChildren(form);
      return;
    }
    const q = p.question || {};
    if (type === "question") {
      add(
        form,
        el("h3", null, p.item_title || row.item_title || "Question"),
        el("p", "message-body", q.text || row.text || row.reason),
        el("p", "context", q.context || row.context || ""),
      );
    } else if (type === "automation") {
      add(
        form,
        el("h3", null, p.name || row.name || "Automatisation"),
        el("p", "message-body", jsonText(p.trigger || p)),
        el(
          "p",
          "small muted",
          p.warning || "Vérifiez le déclencheur et son action.",
        ),
      );
    } else {
      const before = p.before === null ? "Fichier absent" : p.before;
      add(
        form,
        el("h3", null, "Version de départ"),
        el("pre", "message-body", before),
        el("h3", null, "Mémoire proposée"),
        el("pre", "message-body", p.after),
      );
      if (p.stale)
        form.append(
          el(
            "p",
            "error",
            "La mémoire a changé : cette proposition ne peut plus être confirmée.",
          ),
        );
    }
    let input;
    if (type === "question") {
      const l = el("label", null, "Votre réponse");
      l.htmlFor = "decision-answer";
      input = el("textarea");
      input.id = "decision-answer";
      input.required = true;
      input.maxLength = 8192;
      add(form, l, input);
    }
    const err = el("p", "error");
    err.setAttribute("role", "alert");
    const approve = el(
      "button",
      "primary",
      type === "question" ? "Répondre et reprendre" : "Confirmer",
    );
    approve.type = "submit";
    if (p.stale) approve.disabled = true;
    const reject = button("Refuser", "danger", () => resolve("reject"));
    const resolve = async (action) => {
      if (action === "approve" && input && !input.value.trim()) return;
      setBusy(form, true);
      reject.disabled = true;
      const payload = { bot, type, id: row.id, expect: p.revision, action };
      if (action === "approve" && input) payload.answer = input.value.trim();
      try {
        await api("/api/decisions/resolve", payload);
        $("modal").close();
        await navigate(
          { view: "decisions" },
          {
            message:
              action === "approve"
                ? "Décision confirmée."
                : "Décision refusée.",
          },
        );
      } catch (error) {
        err.textContent = error.message;
      } finally {
        setBusy(form, false);
        if (p.stale) approve.disabled = true;
        reject.disabled = false;
      }
    };
    form.addEventListener("submit", (e) => {
      e.preventDefault();
      resolve("approve");
    });
    add(form, err, add(el("div", "dialog-actions"), reject, approve));
    $("modal-content").replaceChildren(form);
  } catch (error) {
    f.textContent = error.message;
    f.classList.add("error");
  }
}
async function decisionsView() {
  await loadDecisions();
  const n = el("div");
  n.append(
    pageHead(
      "CONTRÔLE HUMAIN",
      "Boîte de décisions",
      "Les éléments ci-dessous nécessitent votre décision. Une approbation est toujours liée à sa révision exacte.",
    ),
  );
  const rows = [];
  for (const r of decisionRows) {
    for (const row of array(r.questions))
      rows.push(decisionLine(r.bot, row, "question"));
    for (const row of array(r.automation_proposals))
      rows.push(decisionLine(r.bot, row, "automation"));
    for (const row of array(r.memory_proposals))
      rows.push(decisionLine(r.bot, row, "memory"));
    for (const row of array(r.native_permissions))
      rows.push(nativePermissionLine(r.bot, row));
  }
  n.append(
    rows.length
      ? add(el("div", "grid-cards section"), ...rows)
      : empty("Aucune décision en attente."),
  );
  for (const row of decisionRows.filter((r) => r.error)) {
    n.append(el("p", "notice error", `${row.bot} : ${row.error}`));
  }
  const natives = decisionRows.filter((r) => r.native_chat);
  if (natives.length) {
    const terminalRows = natives.map((r) =>
      add(
        el("div", "list-row"),
        add(
          el("div", "row-main"),
          el("h3", null, r.bot),
          info("Fil : " + (r.native_chat.thread || "main")),
        ),
        button(
          "Voir le fil",
          "secondary",
          go({
            view: "bot",
            id: r.bot,
            thread: r.native_chat.thread || "main",
          }),
        ),
      ),
    );
    n.append(
      add(
        el("section", "card section"),
        el("h2", null, "Terminaux natifs actifs"),
        info(
          "Les demandes d’autorisation signalées par le moteur apparaissent dans cette boîte.",
        ),
        add(el("div", "list"), ...terminalRows),
      ),
    );
  }
  return n;
}
async function searchView(v) {
  const response = await api(`/api/search?q=${encodeURIComponent(v.q)}`);
  const hits = array(response.hits);
  const warnings = array(response.warnings);
  const n = el("div");
  n.append(
    pageHead(
      "RECHERCHE",
      "Résultats",
      `« ${v.q} » · ${hits.length} résultat(s)`,
    ),
  );
  n.append(
    ...(warnings.length ? [section("Recherche partielle", add(el("div", "list"), ...warnings.map((w) => el("p", "error", `${w.bot} : ${w.error}`))))] : []),
    section(
      "Bots et tâches",
      hits.length
        ? add(
            el("div", "list"),
            ...hits.map((h) =>
              add(
                el("div", "list-row"),
                avatar(h.bot),
                add(
                  el("div", "row-main"),
                  el(
                    "div",
                    "row-title",
                    h.kind === "task"
                      ? `#${h.item} · ${h.title}`
                      : h.title || h.bot,
                  ),
                  info(h.kind === "task" ? h.bot : "Bot"),
                ),
                h.state ? badge(h.state) : null,
                button(
                  "Ouvrir",
                  "secondary",
                  go({ view: "bot", id: h.bot, item: h.item }),
                ),
              ),
            ),
          )
        : empty("Aucun résultat trouvé."),
    ),
  );
  return n;
}
async function navigate(v, opts = {}) {
  if (!token) return;
  current = v;
  const seq = ++revision;
  mobile(false);
  renderSidebar();
  $("breadcrumb").textContent = titleFor(v);
  notice(opts.message || "");
  $("page").replaceChildren(empty("Chargement…"));
  try {
    const content =
      v.view === "bot"
        ? await botView(v)
        : v.view === "group"
          ? await groupView(v)
          : v.view === "decisions"
            ? await decisionsView()
            : v.view === "search"
              ? await searchView(v)
              : home();
    if (seq !== revision || !token) return;
    $("page").replaceChildren(content);
    $("workspace").scrollTop = 0;
    const conversation = $("page").querySelector(".message-list");
    if (conversation) conversation.scrollTop = conversation.scrollHeight;
  } catch (err) {
    if (seq === revision && token) {
      $("page").replaceChildren(empty("Impossible de charger cette vue."));
      notice(err.message, true);
    }
  }
}
$("nav-home").addEventListener("click", go({ view: "home" }));
$("nav-decisions").addEventListener("click", go({ view: "decisions" }));
$("refresh").addEventListener("click", async (e) => {
  const b = e.currentTarget;
  b.disabled = true;
  try {
    await loadRoster();
    await loadDecisions();
    await navigate(current);
  } catch (err) {
    notice(err.message, true);
  } finally {
    b.disabled = false;
  }
});
$("search-form").addEventListener("submit", (e) => {
  e.preventDefault();
  const q = $("search-input").value.trim();
  if (q) navigate({ view: "search", q });
});
