// omniread: a library and reader for manga, comics, webtoons and stories. It has one reader and no sign-in.
mod covers;
mod db;
mod import;
mod save;
mod sources;
mod suwayomi;
mod text;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sources::Pages;
use std::{collections::{BTreeMap, HashMap, HashSet}, env, fs, hash::{DefaultHasher, Hash, Hasher}, io::Read, path::Path, process, sync::{mpsc::{sync_channel, Receiver, SyncSender}, Arc, LazyLock, Mutex, MutexGuard}, thread, time::{Duration, Instant}};
use tiny_http::{Header, Method, Request, Response, Server};

const MAX_BODY: u64 = 64 << 20; // a Paperback backup can be large
const MAX_JSON: u64 = 1 << 20;
const LISTEN: &str = "127.0.0.1:80"; // other devices get in only when ADDR says so
const HOSTS: &str = "localhost,127.0.0.1";
const RECHECK: i64 = 4 * 3600; // seconds between looks for new chapters

type Reply = (u16, Value);
type Lacking = (i64, String, String, String, i64); // id, source, sid, name, chapters
static DB: LazyLock<Mutex<Connection>> = LazyLock::new(|| {
    let d = sources::data_dir();
    let c = fs::create_dir_all(&d).map_err(|e| e.to_string()).and_then(|_| db::open(&d.join("omniread.db").to_string_lossy()).map_err(|e| e.to_string()));
    Mutex::new(c.unwrap_or_else(|e| { eprintln!("cannot open the library in {}: {e}", d.display()); process::exit(1) }))
});
type Picture = (Vec<u8>, &'static str);
type CoverList = BTreeMap<(i64, String), Picture>;
type PageSlot = Arc<Mutex<Option<(Instant, Result<Arc<Vec<String>>, Reply>)>>>;
type PageList = HashMap<(i64, String), PageSlot>;
static PAGES: LazyLock<Mutex<PageList>> = LazyLock::new(Default::default);
/// Orders for `watch()`. Size 0: an order gets through only while `watch()` waits for one, so none is lost and none piles up.
static ORDER: LazyLock<(SyncSender<()>, Mutex<Receiver<()>>)> = LazyLock::new(|| { let (s, r) = sync_channel(0); (s, Mutex::new(r)) });

// Never held during a call to a source. A panic in one request must not lock everybody out.
fn lib() -> MutexGuard<'static, Connection> { DB.lock().unwrap_or_else(|e| e.into_inner()) }

fn err(code: u16, m: impl ToString) -> Reply { (code, json!({ "error": m.to_string() })) }
fn oops(e: rusqlite::Error) -> Reply { eprintln!("library: {e}"); err(500, "The library could not do that") }
fn source_err(e: String) -> Reply { eprintln!("source: {e}"); err(502, e) }
fn done() -> Reply { (200, json!({ "ok": true })) }

/// The largest own file, in bytes. A whole volume as CBZ is mostly below 256 MB.
fn max_upload() -> u64 { env::var("MAX_UPLOAD_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(256).saturating_mul(1 << 20) }

/// There is no sign-in, so every request comes through here first. `hosts`: the names of this server. Another name is a
/// web site that points its own name at this address (DNS rebinding). Another site cannot ask /api/ at all. A change must come from our own page, or from a
/// program such as n8n, which sends no Origin.
fn refuse(req: &Request, hosts: &str) -> Option<Reply> {
    let get = |k: &'static str| req.headers().iter().find(|h| h.field.equiv(k)).map(|h| h.value.as_str().to_ascii_lowercase());
    let host = get("Host").unwrap_or_default();
    let name = host.rsplit_once(':').filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit())).map_or(&*host, |(n, _)| n);
    if name.is_empty() || !hosts.split(',').any(|h| h.trim().eq_ignore_ascii_case(name)) { return Some(err(403, "This server does not answer to that name. Add it to ALLOWED_HOSTS")); }
    let ours = get("Sec-Fetch-Site").is_none_or(|s| s == "same-origin" || s == "none")
        && get("Origin").is_none_or(|o| o.split_once("://").is_some_and(|(_, h)| h == host));
    // A picture tag of another site starts a question to a source too. Its link to the page itself still works.
    if req.url().starts_with("/api/") && get("Sec-Fetch-Site").is_some_and(|s| s == "cross-site") { return Some(err(403, "Not from this page")); }
    (!ours && !matches!(req.method(), Method::Get | Method::Head)).then(|| err(403, "Not from this page"))
}

fn header(k: &str, v: &str) -> Header { Header::from_bytes(k, v).expect("header") }

/// Asks the source again for the details and the chapter list of a title.
fn refresh(id: i64, src: &str, sid: &str) -> Result<(), String> {
    let list = sources::chapters(src, sid)?;
    let info = sources::details(src, sid).unwrap_or_else(|e| { eprintln!("details {src} {sid}: {e}"); None });
    let mut c = lib();
    if let Some(f) = info { db::upsert(&c, src, &f).map_err(|e| e.to_string())?; }
    db::set_chapters(&mut c, id, &list).map_err(|e| e.to_string())
}

fn title_view(id: i64, again: bool) -> Reply {
    let t = match lib_title(id) { Ok(t) => t, Err(e) => return e };
    let (src, sid) = (t["source"].as_str().unwrap_or(""), t["sid"].as_str().unwrap_or(""));
    let mut warn = Value::Null;
    let old = src != "none" && db::now() - t["checked"].as_i64().unwrap_or(0) > 3600;
    // A title with chapters shows at once, even when it is old: the page then asks "again" behind it. Only a new title waits for its source.
    let wait = again || old && !lib().query_row("SELECT EXISTS(SELECT 1 FROM chapter WHERE title=?)", [id], |r| r.get(0)).unwrap_or(false);
    if src != "none" && wait {
        if let Err(e) = refresh(id, src, sid) { eprintln!("refresh {src} {sid}: {e}"); warn = json!(e); }
    }
    let c = lib();
    let view = || -> rusqlite::Result<Value> {
        let mut t = db::title(&c, id)?.unwrap_or_default();
        t["chapters"] = Value::Array(db::chapters(&c, id)?);
        let e: Option<(String, bool)> = c.query_row("SELECT shelf, fresh FROM entry WHERE title=?", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        t["shelf"] = json!(e.as_ref().map(|x| &x.0));
        t["fresh"] = json!(e.is_some_and(|x| x.1));
        t["warn"] = warn;
        t["old"] = json!(old && !wait);
        t["saves"] = save::view(&c, id, src)?;
        Ok(t)
    };
    view().map_or_else(oops, |v| (200, v))
}

fn lib_title(id: i64) -> Result<Value, Reply> {
    db::title(&lib(), id).map_err(oops)?.ok_or_else(|| err(404, "This title is not in the library"))
}

fn chapter_sid(id: i64, key: &str) -> Result<String, Reply> {
    lib().query_row("SELECT sid FROM chapter WHERE title=? AND key=?", params![id, key], |r| r.get(0)).optional().map_err(oops)?
        .ok_or_else(|| err(404, "This chapter is not there any more. Go back and open the title again"))
}

/// A saved chapter comes from its file, and only the others from the source.
fn load_pages(id: i64, key: &str) -> Result<Pages, Reply> {
    if let Some(l) = save::pages(id, key) { return Ok(Pages::Images(l)); }
    let t = lib_title(id)?;
    let ch = chapter_sid(id, key)?;
    sources::pages(t["source"].as_str().unwrap_or(""), t["sid"].as_str().unwrap_or(""), &ch).map_err(source_err)
}

fn page_slot(id: i64, key: &str) -> PageSlot {
    let mut p = PAGES.lock().unwrap();
    p.retain(|_, s| s.try_lock().map_or(true, |s| s.as_ref().is_some_and(|(t, _)| t.elapsed() < Duration::from_secs(600))));
    p.entry((id, key.to_string())).or_default().clone()
}
/// The chapter was saved or removed: its pages come from another place now.
fn forget_pages(id: i64, key: &str) { PAGES.lock().unwrap().remove(&(id, key.to_string())); }

/// The reader asks for many pages at one time. The first one gets the list, the others wait for it.
fn image_list(id: i64, key: &str, again: bool) -> Result<Arc<Vec<String>>, Reply> {
    let slot = page_slot(id, key);
    let mut s = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((t, l)) = &*s {
        // MangaDex page addresses work for 15 minutes. A list of a moment ago is new enough for "again", and an error stands for a moment.
        if t.elapsed() < Duration::from_secs(if l.is_err() { 3 } else if again { 30 } else { 600 }) { return l.clone(); }
    }
    let l = load_pages(id, key).and_then(|p| if let Pages::Images(l) = p { Ok(Arc::new(l)) } else { Err(err(404, "This chapter is text")) });
    *s = Some((Instant::now(), l.clone()));
    l
}

fn page_image(id: i64, key: &str, n: usize) -> Result<(Vec<u8>, &'static str), Reply> {
    let get = |again| image_list(id, key, again)?.get(n).ok_or_else(|| err(404, "No such page")).and_then(|u| sources::image(u).map_err(source_err));
    get(false).or_else(|e| if e.0 == 502 { get(true) } else { Err(e) })
}

/// Covers from a source stay in memory (at most 64 MB), so a full shelf does not ask the source again for every device.
/// Every title has one: from its source, else from another catalogue, else a drawn one. The text says how long a browser may keep it.
fn cover(id: i64) -> Result<(Picture, &'static str), Reply> {
    const REAL: &str = "private, max-age=604800";
    static COVERS: Mutex<(usize, CoverList)> = Mutex::new((0, BTreeMap::new()));
    let t = lib_title(id)?;
    let s = |k: &str| t[k].as_str().unwrap_or("").to_string();
    // The better one can come soon, so a browser keeps a drawn cover only for a moment.
    let drawn = || Ok(((covers::draw(&s("name"), &s("author")), "image/svg+xml"), "private, max-age=600"));
    let other = covers::known(&lib(), id, &s("cover")).map_err(oops)?;
    if other.as_deref() == Some("") || covers::waiting(id) { return drawn(); }
    let at = (id, other.clone().unwrap_or(s("cover")));
    if let Some(p) = COVERS.lock().unwrap().1.get(&at) { return Ok((p.clone(), REAL)); }
    let got = if at.1.is_empty() { Err(String::new()) } else if other.is_some() { sources::steady(&at.1) } else { sources::cover(&s("source"), &s("sid"), &at.1) };
    let p = match got {
        Ok(p) => p,
        Err(e) => {
            if !e.is_empty() { eprintln!("cover {id}: {e}"); }
            // The catalogues that are asked know comics only.
            if !["my", "pg"].contains(&s("source").as_str()) && covers::gone(&e) { covers::find(id); }
            return drawn();
        }
    };
    if s("source") != "my" && p.0.len() < 4 << 20 {
        let mut c = COVERS.lock().unwrap();
        if c.0 + p.0.len() > 64 << 20 { *c = Default::default(); }
        if c.1.insert(at, p.clone()).is_none() { c.0 += p.0.len(); }
    }
    Ok((p, REAL))
}

/// A file name from the browser, without anything that could leave the library folder.
fn safe_name(s: &str) -> String {
    let n: String = s.chars().map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { ' ' } else { c }).collect();
    let n = n.trim_matches([' ', '.']);
    // Linux allows 255 bytes. The ending stays, because it says what the file is.
    let (stem, end) = n.rsplit_once('.').filter(|(_, e)| e.len() < 6).map_or((n, String::new()), |(s, e)| (s, format!(".{e}")));
    format!("{}{end}", stem[..stem.floor_char_boundary(200)].trim())
}

fn upload(req: &mut Request, q: &HashMap<String, String>, max: u64) -> Reply {
    let get = |k: &str| safe_name(q.get(k).map_or("", String::as_str));
    let (name, series) = (get("name"), get("title"));
    if name.is_empty() || !sources::FILES.contains(&sources::ext(Path::new(&name)).as_str()) { return err(400, "Use a CBZ, ZIP, EPUB, TXT or HTML file"); }
    let want = req.body_length().map(|n| n as u64);
    if want.is_some_and(|w| w > max) { return err(413, "The file is too large"); }
    let dir = if series.is_empty() { sources::books_dir() } else { sources::books_dir().join(&series) };
    let to = dir.join(&name);
    if to.exists() { return err(409, format!("{name} is already in the library")); }
    let part = dir.join(format!(".{name}.part"));
    let mut save = || -> std::io::Result<u64> {
        fs::create_dir_all(&dir)?;
        let n = std::io::copy(&mut req.as_reader().take(max.saturating_add(1)), &mut fs::File::create(&part)?)?;
        if want.is_some_and(|w| w != n) && n <= max { return Err(std::io::Error::other("the connection closed before the end of the file")); }
        if n <= max { fs::rename(&part, &to)?; }
        Ok(n)
    };
    match save() {
        Ok(n) if n <= max => {
            // A new chapter in a title that is on a shelf counts at once.
            let sid = if series.is_empty() { name } else { series };
            let id: Option<i64> = lib().query_row("SELECT id FROM title WHERE source='my' AND sid=?", [&sid], |r| r.get(0)).optional().unwrap_or(None);
            if let Some(id) = id { if let Err(e) = refresh(id, "my", &sid) { return err(400, e); } }
            done()
        }
        r => {
            let _ = fs::remove_file(&part);
            match r { Err(e) => { eprintln!("upload: {e}"); err(500, "The server could not save the file") } _ => err(413, "The file is too large") }
        }
    }
}

/// A page of a source's list. It stays for 10 minutes, so Back and a second device do not ask the site again.
fn found(src: &str, what: &str, q: &str, page: u32) -> Result<Arc<Vec<sources::Found>>, String> {
    type Lists = HashMap<(String, String, String, u32), (Instant, Arc<Vec<sources::Found>>)>;
    static LISTS: LazyLock<Mutex<Lists>> = LazyLock::new(Default::default);
    let fresh = |t: &Instant| t.elapsed() < Duration::from_secs(600);
    let k = (src.to_string(), what.to_string(), q.to_string(), page);
    if let Some((_, l)) = LISTS.lock().unwrap().get(&k).filter(|(t, _)| fresh(t)) { return Ok(l.clone()); }
    let l = Arc::new(sources::list(src, what, q, page)?);
    if src != "my" && !l.is_empty() {
        let mut c = LISTS.lock().unwrap();
        c.retain(|_, (t, _)| fresh(t));
        if c.len() < 500 { c.insert(k, (Instant::now(), l.clone())); }
    }
    Ok(l)
}

fn list(q: &HashMap<String, String>) -> Reply {
    let get = |k: &str| q.get(k).map_or("", String::as_str);
    let found = match found(get("src"), get("what"), get("q"), get("page").parse().unwrap_or(0).min(300)) { Ok(f) => f, Err(e) => return source_err(e) };
    let mut c = lib();
    let mut save = || -> rusqlite::Result<Vec<Value>> {
        let t = c.transaction()?;
        let ids = found.iter().map(|f| db::upsert(&t, get("src"), f)).collect::<rusqlite::Result<Vec<_>>>()?;
        let on = db::shelves(&t, &ids)?;
        t.commit()?;
        Ok(found.iter().zip(ids).map(|(f, id)| json!({ "id": id, "name": f.name, "author": f.author, "kind": f.kind, "cover": !f.cover.is_empty(), "shelf": on.get(&id) })).collect())
    };
    save().map_or_else(oops, |v| (200, json!(v)))
}

/// An extension is a program that runs on the server, so only the owner may add one. No password set = nobody may.
/// One wrong try each second, for all devices together; the others get an answer at once, so they hold no thread.
fn owner(want: &str, got: &str) -> Result<(), Reply> {
    static ONE: Mutex<()> = Mutex::new(());
    let Ok(_one) = ONE.try_lock() else { return Err(err(429, "Wait a moment, then try again")) };
    if !want.is_empty() && want == got { return Ok(()); }
    thread::sleep(Duration::from_secs(1));
    Err(err(403, "Wrong extension password. The owner sets EXTENSION_PASSWORD in the app's settings"))
}

/// Is this the key in `automation.key`? No file or an empty file = nobody has it. Compares in fixed time.
fn has_key(dir: &Path, got: &str) -> bool {
    let want = fs::read_to_string(dir.join("automation.key")).unwrap_or_default();
    let want = want.trim();
    !want.is_empty() && want.len() == got.len() && want.bytes().zip(got.bytes()).fold(0, |d, (a, b)| std::hint::black_box(d | (a ^ b))) == 0
}

fn order(to: &SyncSender<()>) -> Reply { (200, if to.try_send(()).is_ok() { json!({ "started": true }) } else { json!({ "busy": true }) }) }

/// n8n starts the look for new chapters here.
fn auto_check(req: &Request) -> Reply {
    let got = req.headers().iter().find(|h| h.field.equiv("X-Automation-Key")).map_or("", |h| h.value.as_str());
    if !has_key(&sources::data_dir(), got) { return err(403, "Wrong automation key"); }
    if *req.method() == Method::Post { order(&ORDER.0) } else { err(405, "Not allowed") }
}

fn api(req: &mut Request, path: &str, q: &HashMap<String, String>) -> Reply {
    let post = *req.method() == Method::Post;
    if post && path == "/api/upload" { return upload(req, q, max_upload()); }
    static IMPORT: Mutex<()> = Mutex::new(());
    let import = path == "/api/import";
    let _one = import.then(|| IMPORT.lock().unwrap_or_else(|e| e.into_inner())); // a backup takes much memory
    let max = if import { MAX_BODY } else { MAX_JSON };
    let mut raw = vec![];
    if post && (req.as_reader().take(max + 1).read_to_end(&mut raw).is_err() || raw.len() as u64 > max) { return err(413, "The file is too large"); }
    if post && import {
        return match import::read(&raw) {
            Err(e) => err(400, e),
            Ok(l) => { let n = l.len(); db::import(&mut lib(), &l).map_or_else(oops, |added| (200, json!({ "found": n, "added": added }))) }
        };
    }
    let b: Value = if post { match serde_json::from_slice(&raw) { Ok(v) => v, Err(_) => return err(400, "Not JSON") } } else { Value::Null };
    let s = |k: &str| b[k].as_str().unwrap_or("");
    let parts: Vec<&str> = path.trim_start_matches("/api/").split('/').collect();
    match (post, &parts[..]) {
        (false, ["shelf"]) => db::shelf(&lib()).map_or_else(oops, |v| (200, v)),
        (false, ["saved"]) => save::all(&lib()).map_or_else(oops, |v| (200, v)),
        (false, ["sources"]) => (200, json!(sources::all())),
        (false, ["list"]) => list(q),
        (false, ["extensions"]) => suwayomi::extensions().map_or_else(source_err, |v| (200, v)),
        (true, ["extensions"]) => match owner(&env::var("EXTENSION_PASSWORD").unwrap_or_default(), s("password")) {
            Err(e) => e,
            Ok(()) => suwayomi::change(s("do"), s("id")).map_or_else(source_err, |_| { sources::forget(); done() }),
        },
        (_, ["title", id, rest @ ..]) => {
            let Ok(id) = id.parse::<i64>() else { return err(404, "No such title") };
            let t = match lib_title(id) { Ok(t) => t, Err(e) => return e };
            let src = t["source"].as_str().unwrap_or("");
            let key = q.get("key").map_or("", String::as_str);
            let keys: Vec<&str> = b["keys"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let r = match (post, rest) {
                (false, []) => return title_view(id, q.contains_key("again")),
                (false, ["pages"]) => return match load_pages(id, key) {
                    Ok(Pages::Text(html)) => (200, json!({ "html": html })),
                    Ok(Pages::Images(l)) => { let n = l.len(); *page_slot(id, key).lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), Ok(Arc::new(l)))); (200, json!({ "pages": n })) }
                    Err(e) => e,
                },
                (true, ["shelf"]) if ["", "watchlist", "reading", "completed"].contains(&s("shelf")) => db::shelve(&mut lib(), id, s("shelf")),
                (true, ["read"]) => {
                    let (Some(p), Some(n)) = (b["page"].as_i64(), b["pages"].as_i64()) else { return err(400, "No page") };
                    if n < 1 || !(0..n).contains(&p) { return err(400, "No such page"); }
                    if let Err(e) = chapter_sid(id, s("key")) { return e; }
                    db::read_page(&mut lib(), id, s("key"), p, n)
                }
                (true, ["mark"]) => db::mark(&mut lib(), id, &keys, b["done"] == true),
                (_, ["saves" | "save" | "unsave" | "stop"]) => {
                    let r = match (post, rest[0]) {
                        (false, "saves") => Ok(()),
                        (true, "save") => save::add(id, src, &keys),
                        (true, "unsave") => save::remove(id, s("key")),
                        (true, "stop") => save::stop(id).map_err(oops),
                        _ => return err(404, "Not found"),
                    };
                    return match r { Ok(()) => save::view(&lib(), id, src).map_or_else(oops, |v| (200, v)), Err(e) => e };
                }
                (true, ["link"]) => {
                    let Some(to) = b["to"].as_i64() else { return err(400, "No title") };
                    let t = match lib_title(to) { Ok(t) => t, Err(e) => return e };
                    if let Err(e) = db::link(&mut lib(), id, to) { return oops(e); }
                    if let Err(e) = refresh(to, t["source"].as_str().unwrap_or(""), t["sid"].as_str().unwrap_or("")) { return source_err(e); }
                    Ok(())
                }
                _ => return err(404, "Not found"),
            };
            r.map_or_else(oops, |_| done())
        }
        _ => err(404, "Not found"),
    }
}

fn picture(req: Request, r: Result<(Picture, &str), Reply>) {
    let _ = match r {
        Ok(((b, kind), keep)) => req.respond(Response::from_data(b).with_header(header("Content-Type", kind)).with_header(header("Cache-Control", keep)).with_header(header("X-Content-Type-Options", "nosniff"))),
        Err((code, v)) => req.respond(Response::from_string(v.to_string()).with_status_code(code)),
    };
}

fn answer(mut req: Request) {
    let url = req.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    let q: HashMap<String, String> = query.split('&').filter(|p| !p.is_empty()).map(|p| p.split_once('=').unwrap_or((p, ""))).map(|(k, v)| (k.into(), text::unquote(&v.replace('+', " ")))).collect();
    let refused = refuse(&req, &env::var("ALLOWED_HOSTS").unwrap_or(HOSTS.into()));
    if refused.is_none() && !path.starts_with("/api/") { return site(req, path); }
    // A page of another site cannot add this header, so it cannot change a library.
    let safe = *req.method() == Method::Get || req.headers().iter().any(|h| h.field.equiv("X-Omniread"));
    // n8n is not a page: its key takes the place of that header, for this path only.
    let r = if let Some(r) = refused { r } else if path == "/api/auto/check" { auto_check(&req) } else if !safe { err(403, "Not from this page") } else if !matches!(req.method(), Method::Get | Method::Post) { err(405, "Not allowed") } else {
        let p: Vec<&str> = path.split('/').collect();
        if let ["", "api", "title", id, what @ ("cover" | "page")] = p[..] {
            let id = id.parse().unwrap_or(-1);
            if what == "cover" { return picture(req, cover(id)); }
            let n = q.get("n").and_then(|n| n.parse().ok()).unwrap_or(usize::MAX);
            return picture(req, page_image(id, q.get("key").map_or("", String::as_str), n).map(|p| (p, "private, max-age=86400")));
        }
        api(&mut req, path, &q)
    };
    let res = Response::from_string(r.1.to_string()).with_status_code(r.0).with_header(header("Content-Type", "application/json")).with_header(header("Cache-Control", "no-store"));
    let _ = req.respond(res);
}

fn site(req: Request, path: &str) {
    let (b, kind): (&[u8], _) = match path {
        "/" => (include_bytes!("../site/index.html"), "text/html; charset=utf-8"),
        "/app.js" => (include_bytes!("../site/app.js"), "text/javascript; charset=utf-8"),
        "/style.css" => (include_bytes!("../site/style.css"), "text/css; charset=utf-8"),
        "/icon.svg" => (include_bytes!("../site/icon.svg"), "image/svg+xml"),
        "/icon.png" => (include_bytes!("../site/icon.png"), "image/png"),
        "/manifest.json" => (include_bytes!("../site/manifest.json"), "application/manifest+json"),
        _ => { let _ = req.respond(Response::from_string("Not found").with_status_code(404)); return }
    };
    // The browser sends the tag back; when the file is still the same, it gets a short "not changed" (304).
    let mut h = DefaultHasher::new();
    b.hash(&mut h);
    let tag = format!("{:x}", h.finish());
    let same = req.headers().iter().any(|h| h.field.equiv("If-None-Match") && h.value.as_str().contains(&tag));
    let mut res = Response::from_data(if same { &[] } else { b }).with_status_code(if same { 304 } else { 200 }).with_header(header("Content-Type", kind));
    res.add_header(header("ETag", &format!("W/\"{tag}\"")));
    for (k, v) in [("Cache-Control", "no-cache"), ("X-Content-Type-Options", "nosniff"), ("X-Frame-Options", "DENY"), ("Referrer-Policy", "no-referrer"),
        ("Content-Security-Policy", "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'")] {
        res.add_header(header(k, v));
    }
    let _ = req.respond(res);
}

/// Looks for a title at all sources, by all its names, and moves it to the one with the most chapters.
/// `have`: the chapters it has now. Each site gets its questions one after the other.
fn find_source(id: i64, src: &str, sid: &str, name: &str, have: i64, all: &[Value]) -> Result<(), String> {
    let other = if src == "none" { lib_title(id).ok().map(|t| t["descr"].as_str().unwrap_or("").lines().map(str::to_string).collect()) }
        else { sources::details(src, sid)?.map(|f| f.alts) }.unwrap_or_default();
    let names: Vec<&str> = [name].into_iter().chain(other.iter().map(String::as_str)).collect();
    let want: Vec<String> = names.iter().map(|n| sources::plain(n)).filter(|n| !n.is_empty()).collect();
    let look = |s: &str| {
        // Sites know the Latin names.
        let f = names.iter().enumerate().filter(|(i, n)| *i == 0 || n.is_ascii()).take(6).find_map(|(_, q)| sources::list(s, "search", q, 0)
            .map_err(|e| eprintln!("search {s}: {e}")).ok()?.into_iter().find(|f| f.alts.iter().chain([&f.name]).any(|n| want.contains(&sources::plain(n)))))?;
        let l = sources::chapters(s, &f.sid).map_err(|e| eprintln!("chapters {s}: {e}")).ok()?;
        Some((l.iter().map(|c| c.key()).collect::<HashSet<_>>().len() as i64, s.to_string(), f, l))
    };
    let hits: Vec<_> = thread::scope(|t| {
        // Books share names too often.
        let h: Vec<_> = all.iter().filter_map(|s| s["id"].as_str()).filter(|s| *s != "pg" && *s != src).map(|s| t.spawn(move || look(s))).collect();
        h.into_iter().filter_map(|h| h.join().ok().flatten()).collect()
    });
    let Some((n, to_src, f, l)) = hits.into_iter().rev().max_by_key(|h| h.0) else { return Ok(()) };
    if n <= have && src != "none" { return Ok(()); }
    println!("{name}: {to_src} has {n} chapters, {src} had {have}");
    let mut c = lib();
    let to = db::upsert(&c, &to_src, &f).map_err(|e| e.to_string())?;
    db::link(&mut c, id, to).and_then(|_| db::set_chapters(&mut c, to, &l)).map_err(|e| e.to_string())
}

/// The next title that has no source, or whose source has far fewer chapters than there are.
fn lacking(tried: &HashMap<i64, (usize, Instant)>, n: usize) -> rusqlite::Result<Option<Lacking>> {
    let c = lib();
    let mut q = c.prepare("SELECT id, source, sid, name, have FROM (SELECT t.id, t.source, t.sid, t.name, e.shelf, (SELECT count(*) FROM chapter WHERE title=t.id) have,
          max(coalesce((SELECT max(num) FROM chapter WHERE title=t.id), 0), coalesce(iif(e.upto<1e9, e.upto, 0), 0),
              coalesce((SELECT max(CAST(key AS REAL)) FROM progress WHERE title=t.id AND done), 0)) known
        FROM entry e JOIN title t ON t.id=e.title WHERE t.source NOT IN ('pg','my')) WHERE have=0 OR (have<0.6*known AND shelf<>'completed')")?;
    let l = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    // Again after a day, or when a source was added.
    Ok(l.into_iter().find(|t: &Lacking| tried.get(&t.0).is_none_or(|(m, at)| *m != n || at.elapsed() > Duration::from_secs(86400))))
}

/// Waits for an order, then does all the work that is due. Nothing runs without an order.
fn watch() {
    let mut tried = HashMap::new();
    let orders = ORDER.1.lock().unwrap();
    while orders.recv().is_ok() {
        if let Err(e) = round(&mut tried) { eprintln!("library: {e}"); }
    }
}

/// Looks for new chapters of every title on a shelf, one title at a time, and then for better sources.
/// A library error ends the round: the same title would come back at once.
fn round(tried: &mut HashMap<i64, (usize, Instant)>) -> rusqlite::Result<()> {
    loop {
        let next: Option<(i64, String, String, String)> = lib().query_row(
            db::DUE, params![db::now(), RECHECK], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional()?;
        if let Some((id, src, sid, name)) = next {
            // Written first: a title that fails is not tried again and again, but in one hour.
            lib().execute("UPDATE title SET checked=? WHERE id=?", params![db::now() - RECHECK + 3600, id])?;
            if let Err(e) = refresh(id, &src, &sid) { eprintln!("check {name}: {e}"); }
            lib().execute(db::OLD, [db::now() - 30 * 86400])?;
        } else {
            let all = sources::all();
            let Some((id, src, sid, name, have)) = lacking(tried, all.len())? else { return Ok(()) };
            tried.insert(id, (all.len(), Instant::now()));
            if let Err(e) = find_source(id, &src, &sid, &name, have, &all) { eprintln!("find {name}: {e}"); }
        }
        thread::sleep(Duration::from_secs(1));
    }
}

fn main() {
    drop(lib());
    let addr = env::var("ADDR").unwrap_or(LISTEN.into());
    let server = Arc::new(Server::http(&addr).unwrap_or_else(|e| { eprintln!("cannot listen on {addr}: {e}"); process::exit(1) }));
    println!("omniread listening on {addr}");
    // Pictures come through here, so many requests wait for a source at one time.
    for _ in 0..32 {
        let s = server.clone();
        thread::spawn(move || loop {
            if let Ok(r) = s.recv() { let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| answer(r))); }
        });
    }
    thread::spawn(save::work);
    watch()
}

#[cfg(test)]
mod tests {
    use tiny_http::{Method, Request, TestRequest};
    fn request(m: Method, h: &[(&str, &str)]) -> Request {
        h.iter().fold(TestRequest::new().with_method(m), |r, (k, v)| r.with_header(super::header(k, v))).into()
    }
    #[test]
    fn only_the_names_of_the_server_are_answered() {
        let ok = |host: &str, l: &str| super::refuse(&request(Method::Get, &[("Host", host)]), l).is_none();
        for h in ["localhost", "localhost:8080", "127.0.0.1:8080", "LOCALHOST"] { assert!(ok(h, super::HOSTS), "{h}"); }
        for h in ["", ":80", "evil.example", "evil.example:8080", "localhost.evil.example", "192.0.2.7:8080", "localhost:80:x"] { assert!(!ok(h, super::HOSTS), "{h}"); }
        assert!(super::refuse(&request(Method::Get, &[]), super::HOSTS).is_some());
        for h in ["books:5082", "192.0.2.7:5082", "[::1]:5082", "[::1]"] { assert!(ok(h, "books, 192.0.2.7 ,[::1]"), "{h}"); }
        assert!(!ok("localhost", "books") && !ok("", "") && !ok("", "books,"));
    }
    #[test]
    fn another_site_cannot_change_anything() {
        let ok = |m: Method, h: &[(&str, &str)]| super::refuse(&request(m, &[&[("Host", "localhost:8080")], h].concat()), super::HOSTS).is_none();
        assert!(ok(Method::Post, &[])); // n8n and scripts: no Origin
        assert!(ok(Method::Post, &[("Origin", "http://localhost:8080")]));
        assert!(ok(Method::Post, &[("Origin", "http://localhost:8080"), ("Sec-Fetch-Site", "same-origin")]));
        for o in ["http://evil.example", "http://localhost:9999", "http://localhost", "null", ""] {
            for m in [Method::Post, Method::Put, Method::Delete, Method::Options] { assert!(!ok(m, &[("Origin", o)]), "{o}"); }
        }
        for s in ["cross-site", "same-site"] { assert!(!ok(Method::Post, &[("Sec-Fetch-Site", s)]), "{s}"); }
        assert!(ok(Method::Get, &[("Sec-Fetch-Site", "cross-site")])); // a link to the app
    }
    #[test]
    fn another_site_cannot_ask_the_api() {
        let ok = |path: &str, h: &[(&str, &str)]| {
            let r = h.iter().fold(TestRequest::new().with_path(path).with_header(super::header("Host", "localhost")), |r, (k, v)| r.with_header(super::header(k, v)));
            super::refuse(&r.into(), super::HOSTS).is_none()
        };
        for p in ["/api/search?q=a", "/api/title/1/cover"] {
            assert!(!ok(p, &[("Sec-Fetch-Site", "cross-site")]), "{p}");
            assert!(ok(p, &[("Sec-Fetch-Site", "same-origin")]) && ok(p, &[]), "{p}"); // our page, n8n
        }
        assert!(ok("/", &[("Sec-Fetch-Site", "cross-site")])); // a link to the app
    }
    #[test]
    fn listens_on_this_computer_only() {
        assert!(super::LISTEN.parse::<std::net::SocketAddr>().unwrap().ip().is_loopback());
    }
    #[test]
    fn a_too_large_upload_is_refused_before_it_is_read() {
        let q = [("name".to_string(), "too large.cbz".to_string())].into();
        let r = super::upload(&mut TestRequest::new().with_method(Method::Post).with_body("12345678901").into(), &q, 10);
        assert_eq!(r.0, 413);
        assert!(!super::sources::books_dir().join("too large.cbz").exists());
        assert_eq!(super::max_upload(), 256 << 20);
    }
    #[test]
    fn extensions_need_the_password() {
        assert!(super::owner("", "").is_err());
        assert!(super::owner("right", "wrong").is_err());
        assert!(super::owner("right", "right").is_ok());
    }
    #[test]
    fn automation_needs_the_key() {
        let d = std::env::temp_dir().join(format!("omniread-key-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let put = |s: &str| std::fs::write(d.join("automation.key"), s).unwrap();
        assert!(!super::has_key(&d, "") && !super::has_key(&d, "right"));
        put(" \n");
        assert!(!super::has_key(&d, "") && !super::has_key(&d, " \n"));
        put("right\n");
        assert!(super::has_key(&d, "right"));
        for k in ["", "wrong", "righ", "right2"] { assert!(!super::has_key(&d, k), "{k}"); }
        std::fs::remove_dir_all(&d).unwrap();
    }
    #[test]
    fn an_order_is_taken_once() {
        let (s, r) = std::sync::mpsc::sync_channel(0);
        let (started, busy) = (serde_json::json!({ "started": true }), serde_json::json!({ "busy": true }));
        assert_eq!(super::order(&s).1, busy); // nobody waits for one
        let t = std::thread::spawn(move || { r.recv().unwrap(); r });
        while super::order(&s).1 != started { std::thread::yield_now(); }
        assert_eq!(super::order(&s).1, busy); // the round runs
        assert!(t.join().unwrap().try_recv().is_err()); // and no second order waits
    }
    #[test]
    fn upload_names_stay_in_the_folder() {
        for (a, b) in [("../../etc/x.cbz", "etc x.cbz"), ("..", ""), ("C:\\a\\b.epub", "C  a b.epub"), (".hidden.txt", "hidden.txt"), ("Nova 01.cbz", "Nova 01.cbz"), (&format!("{}.cbz", "\u{6f2b}".repeat(90)), &format!("{}.cbz", "\u{6f2b}".repeat(66)))] { assert_eq!(super::safe_name(a), b); }
    }
}
