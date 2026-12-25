// Omniread page: library, discover, search, title page, reader and settings. The server owns all rules about shelves.
const $ = (s, el = document) => el.querySelector(s);
const $$ = (s, el = document) => [...el.querySelectorAll(s)];
const esc = s => String(s ?? "").replace(/[&<>"']/g, c => `&#${c.charCodeAt(0)};`);
const page = $("#page"), nav = $("#nav");
const SHELVES = { reading: "Reading", watchlist: "Watchlist", completed: "Completed" };
let leave = null, run = 0; // leave: clean-up of the open view; run: number of the open view, so a late answer cannot draw over a new one

async function api(path, body, opt = {}) {
  const r = await fetch("/api/" + path, body === undefined ? opt : { method: "POST", headers: { "X-Omniread": "1" }, body: body instanceof Blob ? body : JSON.stringify(body), ...opt })
    .catch(() => { throw new Error("The server does not answer. Check your network connection"); });
  const v = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(v.error || "That did not work");
  return v;
}
let toastTimer;
function toast(m) { const t = $("#toast"); t.textContent = m; t.hidden = false; clearTimeout(toastTimer); toastTimer = setTimeout(() => t.hidden = true, 4000); }
const tell = e => toast(e.message);

const ICON = {
  library: '<path d="M5 4h3v16H5zM10 4h3v16h-3zM15.2 5l2.9-.8 4 15.4-2.9.8z"/>',
  discover: '<path d="M12 2a10 10 0 1 0 0 20 10 10 0 0 0 0-20zm4.6 5.4-2.7 6.5-6.5 2.7 2.7-6.5z"/>',
  search: '<path d="M10.5 3a7.5 7.5 0 1 0 4.6 13.4l4.7 4.7 1.5-1.5-4.7-4.7A7.5 7.5 0 0 0 10.5 3zm0 2.2a5.300 5.300 0 1 1 0 10.600 5.300 5.300 0 0 1 0-10.600z"/>',
  more: '<path d="M4 6h16v2.200H4zM4 11h16v2.200H4zM4 16h16v2.200H4z"/>',
  back: '<path d="m14.500 5 1.600 1.600L10.700 12l5.400 5.400-1.600 1.600-7-7z"/>',
  check: '<path d="m9.500 17.600-5.100-5.100L6 10.900l3.500 3.500L18 5.900l1.600 1.600z"/>',
  save: '<path d="M11 4h2v8.2l3-3 1.400 1.400L12 16l-5.400-5.400L8 9.200l3 3zM5 18h14v2H5z"/>',
  saved: '<path fill-rule="evenodd" d="M12 2a10 10 0 1 0 0 20 10 10 0 0 0 0-20zm-1 5h2v5.200l2-2 1.400 1.400L12 16l-4.400-4.400L9 10.200l2 2z"/>',
  stop: '<path d="M6.400 5 12 10.600 17.600 5 19 6.400 13.400 12l5.600 5.600-1.400 1.400L12 13.400 6.400 19 5 17.600 10.600 12 5 6.400z"/>',
};
const icon = n => `<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">${ICON[n]}</svg>`;

const chapterName = c => c.num == null ? c.name || "One shot" : `Chapter ${c.num}`;
const chapterLabel = (c, story) => story && c.name ? c.name : chapterName(c);
const ago = s => { const d = (Date.now() / 1000 - s) / 86400; return d < 1 ? "today" : d < 2 ? "yesterday" : d < 30 ? `${Math.floor(d)} days ago` : new Date(s * 1000).toLocaleDateString(); };
const cover = t => `<img src="/api/title/${t.id}/cover" alt="" loading="lazy" decoding="async">`; // the server draws one if there is none

function card(t, line = "") {
  const mark = t.fresh ? '<span class="new">New chapter</span>' : t.shelf && !("total" in t) ? `<span class="on">${SHELVES[t.shelf]}</span>` : "";
  return `<a class="card" href="#/t/${t.id}"><span class="cover"><b>${esc(t.name)}</b>${cover(t)}${mark}</span><span class="name">${esc(t.name)}</span><span class="line">${line || esc(t.author || t.kind || "")}</span></a>`;
}
// A cover that does not load shows the name of the title that is under it.
document.addEventListener("error", e => { if (e.target.closest?.(".cover, .hero")) e.target.remove(); }, true);

// ---- Library ----
function nextLine(t) {
  if (t.source === "none") return "Needs a source";
  if (!t.total) return "No chapters yet";
  if (t.shelf === "completed") return `${t.total} chapter${t.total > 1 ? "s" : ""} read`;
  return t.unread === t.total && !t.next?.page ? `${t.total} chapter${t.total > 1 ? "s" : ""}` : `${t.unread} left`;
}
async function library(shelf) {
  const my = run, all = await api("shelf");
  if (my !== run) return;
  shelf = shelf in SHELVES ? shelf : "reading";
  const of = s => all.filter(t => t.shelf === s), now = of("reading").find(t => t.next);
  const story = now?.kind === "Story", pct = now?.next.pages ? Math.round((now.next.page + 1) / now.next.pages * 100) : 0;
  const empty = { reading: ["Nothing open right now", "Start any chapter and the title appears here by itself."], watchlist: ["No plans yet", "Open a title and choose Watchlist to keep it for later."],
    completed: ["Nothing finished yet", "Read every chapter of a title and it moves here by itself. A new chapter moves it back to Reading."] }[shelf];
  const tabs = `<header class="top"><h1>Library</h1></header><div class="tabs" role="tablist">${Object.entries(SHELVES).map(([k, n]) => `<a role="tab" aria-selected="${k === shelf}" href="#/${k}">${n}<i>${of(k).length}</i></a>`).join("")}</div>`;
  page.innerHTML = `${tabs}${now && shelf === "reading" ? `<section class="hero"><img class="wash" src="/api/title/${now.id}/cover" alt="" fetchpriority="high">
      <a class="cover" href="#/t/${now.id}" tabindex="-1" aria-hidden="true"><b>${esc(now.name)}</b>${cover(now)}</a>
      <div><p class="dim">${now.fresh ? "New chapter" : now.next.page || now.unread < now.total ? "Continue reading" : "Up next"}</p><h2>${esc(now.name)}</h2><p>${esc(chapterLabel(now.next, story))}${now.next.pages && !story ? `, page ${now.next.page + 1} of ${now.next.pages}` : ""}</p>
      ${pct ? `<progress max="100" value="${pct}" aria-label="Chapter progress"></progress>` : ""}<a class="main" href="#/r/${now.id}/${encodeURIComponent(now.next.key)}">${now.next.page ? "Continue" : "Read"}</a></div></section>` : ""}
    ${of(shelf).length ? `<div class="grid">${of(shelf).map(t => card(t, nextLine(t))).join("")}</div>`
      : `<div class="empty"><h2>${empty[0]}</h2><p>${empty[1]}</p><a class="main" href="#/discover">Find something to read</a>${all.length ? "" : '<a class="link" href="#/more">Bring in a Paperback library</a>'}</div>`}`;
}

// ---- Discover and search ----
let sources;
const getSources = async () => sources ||= await api("sources");
// Loads more while the end of the grid is on screen.
function endless(grid, src, what, q) {
  const my = run; let n = 0, busy = false, seen = new Set();
  const end = document.createElement("div"); end.className = "end"; grid.after(end);
  const more = async () => {
    if (busy || my !== run) return;
    busy = true; end.textContent = "Loading";
    try {
      const l = (await api(`list?src=${encodeURIComponent(src)}&what=${what}&q=${encodeURIComponent(q)}&page=${n++}`)).filter(t => !seen.has(t.id) && seen.add(t.id));
      if (my !== run) return;
      grid.insertAdjacentHTML("beforeend", l.map(t => card(t)).join(""));
      if (!l.length) { eye.disconnect(); end.textContent = seen.size ? "" : src === "my" ? "No files yet. Add some in More." : "Nothing found"; return; }
      busy = false; end.textContent = "";
      eye.unobserve(end); eye.observe(end); // asks again when the end is still on screen
    } catch (e) {
      if (my !== run) return;
      n--; end.innerHTML = `<p>${esc(e.message)}</p><button class="quiet">Try again</button>`;
      $("button", end).onclick = () => { busy = false; more(); };
    }
  };
  const eye = new IntersectionObserver(e => e.some(x => x.isIntersecting) && more(), { rootMargin: "600px" });
  eye.observe(end); leave = () => eye.disconnect();
}
async function discover(src = "md", what = "popular") {
  if (what !== "latest") what = "popular"; // it comes from the address
  const my = run, all = await getSources();
  if (my !== run) return;
  const s = all.find(x => x.id === src) || all[0];
  page.innerHTML = `<header class="top"><h1>Discover</h1><p class="dim">${esc(s.about || "")}</p></header>
    <div class="chips">${all.map(x => `<a href="#/discover/${encodeURIComponent(x.id)}/${what}" aria-current="${x === s}">${esc(x.name)}</a>`).join("")}</div>
    ${s.id === "my" ? "" : `<div class="tabs">${[["popular", "Popular"], ["latest", "New chapters"]].map(([k, n]) => `<a aria-current="${k === what}" href="#/discover/${encodeURIComponent(s.id)}/${k}">${s.id === "pg" && k === "latest" ? "New books" : n}</a>`).join("")}</div>`}<div class="grid"></div>`;
  endless($(".grid"), s.id, what, "");
}
async function search(q = "", src = "") {
  const my = run;
  page.innerHTML = `<header class="top"><h1>Search</h1><form class="find" role="search"><input type="search" name="q" value="${esc(q)}" placeholder="Title of a manga, comic or book" aria-label="Search" autocomplete="off" enterkeyhint="search"><button class="main">Search</button></form></header><div id="found"></div>`;
  $(".find").onsubmit = e => { e.preventDefault(); const v = e.target.q.value.trim(); if (v) location.hash = `#/search/${encodeURIComponent(v)}`; };
  if (!q) return $(".find input").focus();
  const out = $("#found"), all = await getSources();
  if (my !== run) return;
  if (src) { out.innerHTML = `<h2 class="rowh">${esc(all.find(s => s.id === src)?.name)}</h2><div class="grid"></div>`; return endless($(".grid"), src, "search", q); }
  out.innerHTML = all.map(s => `<section data-s="${esc(s.id)}"><h2 class="rowh">${esc(s.name)}</h2><p class="end">Searching</p></section>`).join("");
  $$("section", out).forEach(async (el, i) => {
    try {
      const l = await api(`list?src=${encodeURIComponent(all[i].id)}&what=search&q=${encodeURIComponent(q)}`);
      if (!l.length) return el.remove() || out.children.length || (out.innerHTML = '<div class="empty"><h2>Nothing found</h2><p>Try a shorter part of the title.</p></div>');
      $(".rowh", el).innerHTML = `<a href="#/search/${encodeURIComponent(q)}/${encodeURIComponent(all[i].id)}">${esc(all[i].name)}<small>See all</small></a>`;
      $(".end", el).outerHTML = `<div class="row">${l.slice(0, 20).map(t => card(t)).join("")}</div>`;
    } catch (e) { $(".end", el).textContent = e.message; }
  });
}

// ---- Title page ----
let newest = localStorage.getItem("or-newest") !== "0";
// A button changes the page first and saves behind it. saved: the last answer of the server; made: how many changes there were; saving: how many still wait.
let saved, made = 0, saving = 0, queue = Promise.resolve();
let drawn; // the order of the chapters on the page
let asked; // the page visit (run) that already asked the source behind an old list
// A redraw waits for the finger: a new list under it would take the tap for another chapter, or for a hold.
let pressed = false;
addEventListener("pointerdown", () => pressed = true, true);
for (const e of ["pointerup", "pointercancel"]) addEventListener(e, () => setTimeout(() => pressed = false, 50), true);
const lifted = async () => { for (let i = 0; pressed && i < 40; i++) await new Promise(r => setTimeout(r, 50)); };
// Saved chapters: the server has one queue for all titles. saves: chapter key -> its state, for the title on the page; asks: how many orders there were.
let saves, asks = 0, saveTimer;
const waiting = () => Object.values(saves || {}).filter(s => s.state === "wait").length;
function drawSaves(id, ch) {
  clearTimeout(saveTimer);
  if (!saves || !ch.length) return;
  const my = run, of = new Map(ch.map(c => [c.key, c]));
  $$("[data-save]").forEach(b => {
    const s = saves[b.dataset.save], st = s?.state || "", note = $("i", b.parentElement);
    const line = { wait: s?.page ? `${s.rest ? "The source asked for a break at" : "Saving"} page ${s.page} of ${s.pages}` : "Waiting to be saved", done: "Saved", fail: `Not saved. ${s?.error}` }[st] || "";
    note.textContent = line && note.nextSibling ? `${line} · ` : line;
    if (b.dataset.state === st) return;
    b.dataset.state = st; b.innerHTML = st === "fail" ? "Try again" : icon({ wait: "stop", done: "saved" }[st] || "save");
    b.setAttribute("aria-label", `${{ wait: "Do not save", done: "Remove the saved copy of", fail: "Try again to save" }[st] || "Save"} ${chapterName(of.get(b.dataset.save) || {})}`);
  });
  const n = waiting(), all = $("#saveall"); all.textContent = n ? `Stop saving (${n})` : "Save all"; all.hidden = !n && ch.every(c => saves[c.key]?.state === "done");
  if (n) saveTimer = setTimeout(async () => {
    const a = asks, v = await api(`title/${id}/saves`).catch(() => null);
    await lifted();
    if (my === run) { if (v && a === asks) saves = v; drawSaves(id, saved.chapters); }
  }, 2000);
}
async function title(id, again, known) {
  const my = run, n = made, a = asks;
  if (!$(".title")) page.innerHTML = '<p class="end">Opening</p>';
  const t = known || await api(`title/${id}${again ? "?again" : ""}`);
  if (!known) await lifted();
  if (my !== run) return;
  if (!known && n !== made) return again && !saving ? title(id) : undefined; // a change after the question: its save asks again
  if (!known) { saved = t; if (a === asks) saves = t.saves; }
  const story = t.kind === "Story", ch = t.chapters, left = ch.filter(c => !c.done);
  const last = ch.findLastIndex(c => c.done), next = ch.filter(c => !c.done && c.page).pop() || ch.slice(last + 1).find(c => !c.done) || left[0];
  const src = (await getSources()).find(s => s.id === t.source)?.name;
  if (my !== run) return;
  const bits = [t.author, t.kind, t.status && (/^completed$/i.test(t.status) ? "Finished" : t.status[0].toUpperCase() + t.status.slice(1).toLowerCase()), src].filter(Boolean);
  const top = scrollY; document.title = `${t.name} - Omniread`;
  // New chapters come in above the others: the first one on the screen keeps its place, so a tap lands where it was aimed.
  const y = b => b.getBoundingClientRect().top, first = (!known || known === saved) && drawn === newest && $$(".chapters [data-key]").find(b => y(b) > 0 && y(b) < innerHeight), was = first && y(first);
  drawn = newest;
  page.innerHTML = `<article class="title"><header><img class="wash" src="/api/title/${id}/cover" alt="" fetchpriority="high"><span class="cover"><b>${esc(t.name)}</b>${cover(t)}</span>
      <div class="info"><h1>${esc(t.name)}</h1><p class="dim">${bits.map(esc).join(" · ")}</p>
      ${next ? `<a class="main" href="#/r/${id}/${encodeURIComponent(next.key)}">${story && last < 0 && !next.page ? "Start reading" : `${next.page ? "Continue" : last < 0 ? "Start" : "Read"} ${esc(chapterLabel(next, story))}`}</a>` : ch.length ? `<a class="quiet" href="#/r/${id}/${encodeURIComponent(ch[0].key)}">Read again</a>` : ""}
      <div class="shelfpick" role="group" aria-label="Shelf">${["watchlist", "reading", "completed"].map(k => `<button data-shelf="${k}" aria-pressed="${t.shelf === k}">${SHELVES[k]}</button>`).join("")}</div>
      ${t.shelf ? '<button class="link" data-shelf="">Remove from library</button>' : ""}</div></header>
    ${t.warn ? `<p class="warn">New chapters could not be checked: ${esc(t.warn)}</p>` : ""}
    ${t.descr ? `<p class="descr">${esc(t.descr)}</p><button class="link" id="desc" aria-expanded="false" hidden>Read more</button>` : ""}
    ${t.source === "none" ? `<div class="empty"><h2>This title needs a source</h2><p>It came from an import, and no source has a title with the same name yet. Search for it and choose the right one. Your progress moves with it.</p>
      <form class="find"><input type="search" name="q" value="${esc(t.name)}" aria-label="Search"><button class="main">Search</button></form><div id="pick"></div></div>`
    : `<div class="chaph"><h2>${ch.length || "No"} chapter${ch.length === 1 ? "" : "s"}${left.length && left.length < ch.length ? `<small>${left.length} unread</small>` : ""}</h2>${story || ch.length < 2 ? "" : `<button class="link" id="order">${newest ? "Newest first" : "Oldest first"}</button>`}${t.saves && ch.length ? '<button class="link" id="saveall"></button>' : ""}<button class="link" id="again">Check now</button></div>
      ${ch.length ? `<ol class="chapters">${(newest && !story ? [...ch].reverse() : ch).map(c => `<li class="${c.done ? "done" : ""}"><a href="#/r/${id}/${encodeURIComponent(c.key)}"><b>${esc(chapterLabel(c, story))}</b>
        <small><i></i>${[c.num != null && !story ? c.name : "", c.grp, c.at, !c.done && c.page ? (story ? `${c.page + 1}% read` : `page ${c.page + 1} of ${c.pages}`) : ""].filter(Boolean).map(esc).join(" · ")}</small></a>${t.saves ? `<button data-save="${esc(c.key)}"></button>` : ""}
        <button data-key="${esc(c.key)}" aria-label="${c.done ? "Mark as unread" : "Mark as read"}" aria-pressed="${c.done}">${icon("check")}</button></li>`).join("")}</ol>
        ${left.length ? '<p class="dim hint">Hold a check mark to mark every chapter up to there as read.</p>' : ""}`
      : `<div class="empty"><p>${esc(src || "This source")} has no English chapters of this title to read here.</p><a class="main" href="#/search/${encodeURIComponent(t.name)}">Search every source</a></div>`}`}</article>`;
  if (top) scrollTo(0, top);
  const same = first && $$(".chapters [data-key]").find(b => b.dataset.key === first.dataset.key); if (same) scrollBy(0, y(same) - was);
  // A list that fits the screen cannot scroll, so its rows did move: a tap in the next moment was aimed at the old place.
  const moved = same && Math.abs(y(same) - was) > 4 ? Date.now() + 300 : 0;
  const act = (path, body, change) => {
    const now = structuredClone(t); change(now); made++; saving++;
    title(id, false, now);
    const end = () => { if (!--saving && my === run) title(id).catch(() => my === run && title(id, false, saved)); };
    queue = queue.then(() => api(`title/${id}/${path}`, body)).catch(tell).then(end);
  };
  const mark = (keys, done) => act("mark", { keys, done }, v => v.chapters.forEach(c => { if (keys.includes(c.key)) { c.done = done; if (!done) c.page = 0; } }));
  $$("[data-shelf]").forEach(b => b.onclick = () => act("shelf", { shelf: b.dataset.shelf }, v => { v.shelf = b.dataset.shelf; if (v.shelf === "completed") v.chapters.forEach(c => c.done = true); }));
  // The chapter list is older than an hour: it is on the page already, and new chapters come in when the source answers.
  if (t.old && asked !== my) { asked = my; api(`title/${id}?again`).then(async v => {
    await lifted();
    const plain = x => JSON.stringify({ ...x, checked: 0, old: false, saves: 0 });
    if (my !== run || plain(v) === plain(t)) return;
    if (made === n) title(id, false, saved = v); else if (!saving) title(id).catch(tell);
  }).catch(() => {}); }
  const d = $(".descr"), db = $("#desc"); if (d) { db.hidden = d.scrollHeight <= d.clientHeight; db.onclick = d.onclick = () => { if (db.hidden || String(getSelection())) return; const on = d.classList.toggle("open"); db.setAttribute("aria-expanded", on); db.textContent = on ? "Show less" : "Read more"; }; }
  if ($("#order")) $("#order").onclick = () => { newest = !newest; localStorage.setItem("or-newest", newest ? "1" : "0"); title(id); };
  if ($("#again")) $("#again").onclick = e => { e.target.textContent = "Checking"; title(id, true).catch(tell); };
  $$(".chapters [data-key]").forEach(b => {
    const k = b.dataset.key, done = b.getAttribute("aria-pressed") === "true"; let timer, held = false;
    b.onpointerdown = () => { held = Date.now() < moved; if (!held) timer = setTimeout(() => { if (!b.isConnected) return; held = true; mark(ch.slice(0, ch.findIndex(c => c.key === k) + 1).map(c => c.key), true); }, 550); };
    b.onpointerup = b.onpointerleave = b.onpointercancel = () => clearTimeout(timer);
    b.oncontextmenu = e => e.preventDefault();
    b.onclick = () => { if (!held) mark([k], !done); held = false; };
  });
  drawSaves(id, ch);
  const order = (path, body) => { asks++; api(`title/${id}/${path}`, body).then(v => { if (my === run) { saves = v; drawSaves(id, ch); } }).catch(tell); };
  $$("[data-save]").forEach(b => b.onclick = () => {
    const k = b.dataset.save, st = saves[k]?.state;
    if (!st || st === "fail") return order("save", { keys: [k] });
    if (st === "wait" || confirm(`Remove the saved copy of ${chapterName(ch.find(c => c.key === k))}? The other saved chapters stay.`)) order("unsave", { key: k });
  });
  if ($("#saveall")) $("#saveall").onclick = () => {
    if (waiting()) return order("stop", {});
    const keys = ch.filter(c => saves[c.key]?.state !== "done").map(c => c.key);
    if (confirm(`Save ${keys.length} chapter${keys.length === 1 ? "" : "s"} on the server? They load one after the other.`)) order("save", { keys });
  };
  const f = $(".title .find"); if (f) f.onsubmit = async e => {
    e.preventDefault(); const pick = $("#pick"); pick.innerHTML = '<p class="end">Searching</p>';
    const rows = await Promise.all((await getSources()).map(async s => [s, await api(`list?src=${encodeURIComponent(s.id)}&what=search&q=${encodeURIComponent(f.q.value)}`).catch(() => [])]));
    pick.innerHTML = rows.filter(r => r[1].length).map(([s, l]) => `<h3 class="rowh">${esc(s.name)}</h3><div class="row">${l.slice(0, 12).map(x => card(x)).join("")}</div>`).join("") || '<p class="end">Nothing found</p>';
    $$("a.card", pick).forEach(a => a.onclick = e => { e.preventDefault(); const to = +a.hash.split("/")[2]; toast("Moving your progress"); api(`title/${id}/link`, { to }).then(() => location.replace(`#/t/${to}`)).catch(tell); });
  };
}

// ---- Reader ----
const pref = (k, d) => localStorage.getItem(k) ?? d;
async function reader(id, key) {
  const my = run;
  document.body.className = "reading"; nav.hidden = true;
  page.innerHTML = '<p class="end">Opening</p>';
  const t = await api(`title/${id}`), i = t.chapters.findIndex(c => c.key === key), c = t.chapters[i];
  if (my !== run) return;
  if (!c) return location.replace(`#/t/${id}`);
  const got = await api(`title/${id}/pages?key=${encodeURIComponent(key)}`).catch(e => ({ error: e.message }));
  if (my !== run) return;
  const story = "html" in got, total = story ? 100 : got.pages || 0, next = t.chapters[i + 1], prev = t.chapters[i - 1];
  const go = x => location.replace(`#/r/${id}/${encodeURIComponent(x.key)}`);
  document.title = `${t.name} - Omniread`;
  let at = c.done || c.page >= total ? 0 : c.page, sent = -1, timer;

  const name = chapterLabel(c, t.kind === "Story");
  let mode = pref(`or-mode-${id}`, story ? "text" : /Manhwa|Manhua|Webtoon/.test(t.kind) ? "strip" : t.kind === "Manga" ? "rtl" : "ltr");
  page.innerHTML = `<header class="rbar"><a href="#/t/${id}" aria-label="Back to the title">${icon("back")}</a><span><b>${esc(t.name)}</b><small>${esc(name)}</small></span>
      ${story ? '<button data-size="-1" aria-label="Smaller text">A−</button><button data-size="1" aria-label="Larger text">A+</button><button id="paper">Paper</button>'
      : `<select aria-label="Reading direction">${[["rtl", "Right to left"], ["ltr", "Left to right"], ["strip", "Scroll"]].map(([k, n]) => `<option value="${k}"${k === mode ? " selected" : ""}>${n}</option>`).join("")}</select>`}</header>
    <div class="sheet"></div>
    <footer class="rbar"><button id="prev" ${prev ? "" : "disabled"}>Previous</button><input type="range" min="0" max="${Math.max(total - 1, 0)}" value="${at}" aria-label="Page"><output></output><button id="next">${next ? "Next" : "Finish"}</button></footer>`;
  const sheet = $(".sheet"), slide = $("input[type=range]"), out = $("output");
  if (got.error || !total) {
    sheet.innerHTML = `<div class="empty"><h2>This chapter did not open</h2><p>${esc(got.error || "The source has no pages for it.")}</p><button class="main">Try again</button></div>`;
    $("button", sheet).onclick = () => { run++; reader(id, key).catch(tell); };
  }
  // The server marks the chapter as read when the last page is reached, and then moves the title between shelves.
  const save = now => { clearTimeout(timer); if (at === sent || !total) return; const f = () => { sent = at; api(`title/${id}/read`, { key, page: at, pages: total }, { keepalive: true }).catch(e => { sent = -1; tell(e); }); }; now ? f() : timer = setTimeout(f, 400); };
  const show = n => { at = Math.max(0, Math.min(total - 1, n)); slide.value = at; out.textContent = story ? `${at + 1}%` : `${at + 1} / ${total}`; save(at === total - 1); };
  const src = n => `/api/title/${id}/page?key=${encodeURIComponent(key)}&n=${n}`;
  const bars = on => document.body.classList.toggle("bare", on === undefined ? undefined : !on);
  const endCard = `<div class="after"><p>End of ${esc(name)}</p>${next ? `<button class="main">Next: ${esc(chapterLabel(next, t.kind === "Story"))}</button>` : `<h2>You are up to date</h2><a class="main" href="#/completed">Open your library</a>`}</div>`;
  const forward = () => next ? (save(true), go(next)) : (save(true), location.hash = `#/t/${id}`);
  let stop = () => {}, jump = () => {};

  const broken = img => { const b = document.createElement("button"); b.className = "broken quiet"; b.textContent = `Page ${+img.dataset.n + 1} did not load. Try again`; b.onclick = e => { e.stopPropagation(); img.hidden = false; img.src = src(img.dataset.n) + "&t=" + Date.now(); b.remove(); }; img.hidden = true; img.after(b);
    // A source that asked for a break answers again later: three tries by itself.
    const n = img.dataset.tries = +(img.dataset.tries || 0) + 1; if (n < 4) setTimeout(() => b.isConnected && b.click(), 31000); };

  function strip() {
    sheet.className = "sheet strip";
    sheet.innerHTML = Array.from({ length: total }, (_, n) => `<img data-n="${n}" alt="Page ${n + 1}">`).join("") + endCard;
    const imgs = $$("img", sheet);
    const load = n => { const m = imgs[n]; if (m && !m.src) m.src = src(n); };
    imgs.forEach(m => {
      m.onload = () => { const h = m.offsetHeight; m.classList.add("in"); const d = m.offsetHeight - h; if (m.getBoundingClientRect().top < 0 && d) scrollBy(0, d); }; // a page above that gets its real height must not move the text you read
      m.onerror = () => broken(m);
    });
    const track = () => {
      const mid = innerHeight / 2; let n = imgs.findIndex(m => (m.hidden ? m.nextSibling : m).getBoundingClientRect().bottom > mid);
      if (n < 0 || $(".after", sheet).getBoundingClientRect().top < innerHeight) n = total - 1;
      if (n === total - 1 && !imgs[n].classList.contains("in")) n = Math.min(at, n); // the last page counts when it is really there
      for (let k = n - 1; k <= n + 10; k++) load(k); // the browser asks for 6 at one time
      if (n !== at || sent < 0) show(n);
    };
    jump = n => { load(n); imgs[n].scrollIntoView(); };
    if (at) jump(at); else scrollTo(0, 0);
    addEventListener("scroll", track, { passive: true }); const beat = setInterval(track, 700); track();
    sheet.onclick = e => e.target.closest("button, a") || bars();
    stop = () => { removeEventListener("scroll", track); clearInterval(beat); };
  }
  function single() {
    sheet.className = "sheet single"; scrollTo(0, 0);
    let over = false; const ahead = new Set(); // asked for once, also when a page does not load
    jump = n => {
      over = n >= total;
      if (over) { sheet.innerHTML = endCard; $("button", sheet)?.addEventListener("click", forward); return; }
      sheet.innerHTML = `<img data-n="${n}" src="${src(n)}" alt="Page ${n + 1}">`;
      const m = $("img", sheet); m.onerror = () => broken(m);
      m.onload = () => {
        show(n); // a page counts as read when it is on the screen
        if (!localStorage.getItem(`or-mode-${id}`) && m.naturalHeight > m.naturalWidth * 2.2) { mode = $("select").value = "strip"; start(); return; }
        for (let k = n + 1; k <= n + 10 && k < total; k++) if (!ahead.has(k)) { ahead.add(k); new Image().src = src(k); }
      };
      out.textContent = `${n + 1} / ${total}`; at = n; slide.value = n;
    };
    const step = d => { if (over && d > 0) forward(); else if (over) jump(total - 1); else if (at + d >= 0) jump(at + d); else if (prev) go(prev); };
    let x0 = null, y0, swiped = false;
    sheet.onpointerdown = e => { if (e.isPrimary) { x0 = e.clientX; y0 = e.clientY; swiped = false; } };
    sheet.onpointerup = e => { const dx = e.clientX - x0; if (x0 !== null && !(visualViewport?.scale > 1.05) && Math.abs(dx) > 50 && Math.abs(dx) > 2 * Math.abs(e.clientY - y0)) { swiped = true; step((dx < 0) === (mode === "ltr") ? 1 : -1); } x0 = null; };
    sheet.onclick = e => {
      if (swiped || e.target.closest("button, a")) return;
      const p = e.clientX / innerWidth; if (p > .33 && p < .67) return bars();
      step((p > .5) === (mode === "ltr") ? 1 : -1);
    };
    const keys = e => { if (e.target.matches("input, select")) return; const d = { ArrowRight: mode === "ltr" ? 1 : -1, ArrowLeft: mode === "ltr" ? -1 : 1, " ": 1, ArrowDown: 1, ArrowUp: -1 }[e.key]; if (d) { e.preventDefault(); step(d); } };
    addEventListener("keydown", keys); stop = () => { removeEventListener("keydown", keys); sheet.onpointerdown = sheet.onpointerup = null; };
    jump(at);
  }
  function text() {
    sheet.className = "sheet text"; sheet.innerHTML = got.html + endCard; // the server lets only bare text tags through
    const size = d => { const v = Math.max(14, Math.min(30, +pref("or-size", 19) + d)); localStorage.setItem("or-size", v); sheet.style.fontSize = v + "px"; };
    size(0); $$("[data-size]").forEach(b => b.onclick = () => size(+b.dataset.size));
    const paper = on => { document.body.classList.toggle("paper", on); localStorage.setItem("or-paper", on ? 1 : 0); };
    paper(pref("or-paper", "0") === "1"); $("#paper").onclick = () => paper(!document.body.classList.contains("paper"));
    const room = () => $(".after", sheet).offsetTop - innerHeight;
    const track = () => { const r = room(), n = r <= 0 || scrollY >= r ? 99 : Math.floor(scrollY / r * 99); if (n !== at || sent < 0) show(n); };
    jump = n => scrollTo(0, room() * n / 99);
    if (at) jump(at); else scrollTo(0, 0);
    addEventListener("scroll", track, { passive: true }); track();
    sheet.onclick = e => e.target.closest("button, a") || String(getSelection()) || bars();
    stop = () => removeEventListener("scroll", track);
  }
  const start = () => { stop(); sent = -1; story ? text() : mode === "strip" ? strip() : single(); $(".after button")?.addEventListener("click", forward); };
  if (total) start();
  bars(true);
  const pick = $("select"); if (pick) pick.onchange = () => { mode = pick.value; localStorage.setItem(`or-mode-${id}`, mode); if (total) start(); };
  slide.oninput = () => total && jump(+slide.value);
  $("#next").onclick = forward; $("#prev").onclick = () => { save(true); go(prev); };
  leave = () => { stop(); save(true); document.body.className = ""; };
}

// ---- More ----
async function more() {
  const my = run;
  page.innerHTML = `<header class="top"><h1>More</h1></header><div class="cards">
    <section><h2>Bring in your Paperback library</h2><p>In Paperback, make a backup and share the file to this device, then choose it here. Titles, shelves and read chapters come over. Titles then look for a source by themselves.</p>
      <label class="main file">Choose backup file<input type="file" id="backup"></label><p class="result" role="status"></p></section>
    <section><h2>Add titles as a list</h2><p>One title on each line. Add the last chapter you read after a bar, for example <kbd>Tin Kettle | 1100</kbd>.</p>
      <form id="lines"><textarea name="t" rows="5" aria-label="Titles" required></textarea><select name="shelf" aria-label="Shelf">${Object.entries(SHELVES).map(([k, n]) => `<option value="${k}">${n}</option>`).join("")}</select><button class="main">Add titles</button></form><p class="result" role="status"></p></section>
    <section><h2>Add your own files</h2><p>CBZ and ZIP comics, EPUB books, and text files. Give several files one title to read them as its chapters.</p>
      <form id="up"><input name="title" placeholder="Title (optional for a single book)" aria-label="Title"><label class="main file">Choose files<input type="file" name="f" multiple accept=".cbz,.zip,.epub,.txt,.html,.htm"></label></form><p class="result" role="status"></p></section>
    <section id="kept"><h2>Saved chapters</h2><p class="dim">Loading</p></section>
    <section id="ext"><h2>Sources</h2><p class="dim">Loading</p></section>
    <section><h2>On your phone</h2><p>Open the share menu of the browser and choose <b>Add to Home Screen</b>. Omniread then opens like an app. Keep the device on the same private network.</p></section></div>`;
  const say = (el, m) => $(".result", el.closest("section")).textContent = m;
  const bring = async (el, blob) => { say(el, "Reading"); try { const r = await api("import", blob); say(el, `Added ${r.added} of ${r.found} titles.${r.added < r.found ? " The rest were already in your library." : ""}`); } catch (e) { say(el, e.message); } };
  $("#backup").onchange = e => e.target.files[0] && bring(e.target, e.target.files[0]);
  $("#lines").onsubmit = e => { e.preventDefault(); bring(e.target, new Blob([`#${e.target.shelf.value}\n${e.target.t.value}`])); };
  const up = $("#up"); up.f.onchange = async () => {
    const files = [...up.f.files], name = up.title.value.trim(); let n = 0;
    if (files.length > 1 && !name) return say(up, "Give the files a title first."), up.f.value = "";
    for (const f of files) { say(up, `Sending ${f.name} (${n + 1} of ${files.length})`); try { await api(`upload?title=${encodeURIComponent(name)}&name=${encodeURIComponent(f.name)}`, f); n++; } catch (e) { return say(up, `${f.name}: ${e.message}`); } }
    up.f.value = ""; say(up, `Added ${n} file${n === 1 ? "" : "s"}. Open Discover, then My files.`);
  };
  extensions(my);
  const gb = n => n < 2 ** 30 ? `${Math.ceil(n / 2 ** 20)} MB` : `${+(n / 2 ** 30).toFixed(1)} GB`, v = await api("saved").catch(e => ({ error: e.message }));
  if (my === run) $("#kept").innerHTML = `<h2>Saved chapters</h2><p>${esc(v.error || `${gb(v.used)} of ${gb(v.limit)} used. Save chapters on the page of a title. The reader then opens them without the source.`)}</p>
    <ul class="exts">${(v.titles || []).map(t => `<li><a href="#/t/${t.id}"><b>${esc(t.name)}</b><small>${t.count} chapter${t.count === 1 ? "" : "s"}, ${gb(t.bytes)}</small></a></li>`).join("")}</ul>`;
}
let extPassword = ""; // kept only while the page is open
async function extensions(my, q = "") {
  const box = $("#ext"); let v;
  try { v = await api("extensions"); } catch (e) { box.innerHTML = `<h2>Sources</h2><p>${esc(e.message)}</p>`; return; }
  if (my !== run) return;
  const row = e => `<li><span><b>${esc(e.name)}</b><small>${esc([e.lang, e.version, e.obsolete ? "no longer maintained" : ""].filter(Boolean).join(" · "))}</small></span>${e.installed && e.update ? `<button class="quiet" data-do="update" data-id="${esc(e.id)}">Update</button>` : ""}<button class="quiet" data-do="${e.installed ? "remove" : "install"}" data-id="${esc(e.id)}">${e.installed ? "Remove" : "Install"}</button></li>`;
  const draw = () => { const w = q.toLowerCase(), l = v.extensions.filter(e => e.installed || w && e.name.toLowerCase().includes(w)); $("ul.exts", box).innerHTML = l.slice(0, 60).map(row).join("") || "<li>No extension is installed</li>"; };
  box.innerHTML = `<h2>Sources</h2><p>MangaDex, Project Gutenberg and your own files are built in. For other sites, add the address of an extension repository. An extension is a program from its author, so add only repositories that you trust. The password is EXTENSION_PASSWORD in the settings of the Omniread app.</p>
    <input type="password" id="extpass" placeholder="Extension password" aria-label="Extension password" autocomplete="current-password">
    <ul class="repos">${v.repos.map(r => `<li><span>${esc(r)}</span><button class="quiet" data-do="unrepo" data-id="${esc(r)}">Remove</button></li>`).join("")}</ul>
    <form id="repo"><input name="u" type="url" placeholder="Repository address" aria-label="Repository address" required><button class="main">Add repository</button></form>
    ${v.extensions.length ? `<input type="search" id="extq" placeholder="Find one of ${v.extensions.length} extensions" aria-label="Find an extension" value="${esc(q)}">` : ""}<ul class="exts"></ul>`;
  draw();
  $("#extpass").value = extPassword; $("#extpass").oninput = e => { extPassword = e.target.value; };
  const act = async (what, id, b) => { if (b) { b.disabled = true; b.textContent = "Working"; } try { await api("extensions", { do: what, id, password: extPassword }); sources = null; } catch (e) { tell(e); } if (my === run) extensions(my, q); };
  box.onclick = e => { const b = e.target.closest("[data-do]"); if (b) act(b.dataset.do, b.dataset.id, b); };
  $("#repo").onsubmit = e => { e.preventDefault(); act("repo", e.target.u.value.trim(), $("button", e.target)); };
  if ($("#extq")) $("#extq").oninput = e => { q = e.target.value.trim(); draw(); };
}

// ---- Routes ----
const places = {}; let spot = history.state?.spot || 0; // scroll place of every history step, so Back returns to it
history.scrollRestoration = "manual";
async function route() {
  leave?.(); leave = null; const my = ++run; document.title = "Omniread"; document.body.className = "";
  const [a = "", b, c] = location.hash.slice(2).split("/").map(s => { try { return decodeURIComponent(s); } catch { return s; } });
  const tab = a === "discover" ? 1 : a === "search" ? 2 : a === "more" ? 3 : a === "t" ? -1 : 0;
  nav.hidden = a === "r";
  nav.innerHTML = `<a class="brand" href="#/"><img src="/icon.svg" alt="" width="28" height="28">Omniread</a>` + [["#/", "library", "Library"], ["#/discover", "discover", "Discover"], ["#/search", "search", "Search"], ["#/more", "more", "More"]].map(([h, i, n], k) => `<a href="${h}" ${k === tab ? 'aria-current="page"' : ""}>${icon(i)}<span>${n}</span></a>`).join("");
  try {
    await (a === "discover" ? discover(b, c) : a === "search" ? search(b, c) : a === "more" ? more() : a === "t" ? title(+b) : a === "r" ? reader(+b, c) : library(a));
    if (my === run && a !== "r") scrollTo(0, places[history.state?.spot] || 0);
  } catch (e) { if (my === run) { page.innerHTML = `<div class="empty"><h2>That did not open</h2><p>${esc(e.message)}</p><button class="main">Try again</button></div>`; $(".empty button").onclick = route; } }
}
addEventListener("scroll", () => { if (!document.body.classList.contains("reading")) places[spot] = scrollY; }, { passive: true });
addEventListener("hashchange", () => { if (history.state?.spot == null) history.replaceState({ spot: Date.now() }, ""); spot = history.state.spot; if (places[spot] == null) page.innerHTML = ""; route(); });
if (history.state?.spot == null) history.replaceState({ spot: Date.now() }, ""); spot = history.state.spot;
document.addEventListener("visibilitychange", () => document.hidden || document.body.classList.contains("reading") || /^#\/(reading|watchlist|completed)?$/.test(location.hash || "#/") && route());
addEventListener("pagehide", () => leave?.());
route();
