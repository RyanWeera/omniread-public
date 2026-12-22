// omniread: a library and reader for manga, comics, webtoons and stories. It has one reader and no sign-in.
mod db;
mod import;
mod sources;
mod suwayomi;
mod text;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sources::Pages;
use std::{collections::HashMap, env, fs, io::Read, path::Path, process, sync::{Arc, LazyLock, Mutex, MutexGuard}, thread, time::{Duration, Instant}};
use tiny_http::{Header, Method, Request, Response, Server};

const MAX_BODY: u64 = 64 << 20; // a Paperback backup can be large
const MAX_JSON: u64 = 1 << 20;
const MAX_UPLOAD: u64 = 4 << 30;
const RECHECK: i64 = 4 * 3600; // seconds between looks for new chapters

type Reply = (u16, Value);
static DB: LazyLock<Mutex<Connection>> = LazyLock::new(|| {
    let d = sources::data_dir();
    let c = fs::create_dir_all(&d).map_err(|e| e.to_string()).and_then(|_| db::open(&d.join("omniread.db").to_string_lossy()).map_err(|e| e.to_string()));
    Mutex::new(c.unwrap_or_else(|e| { eprintln!("cannot open the library in {}: {e}", d.display()); process::exit(1) }))
});
type PageList = HashMap<(i64, String), (Instant, Arc<Vec<String>>)>;
static PAGES: LazyLock<Mutex<PageList>> = LazyLock::new(Default::default);

// Never held during a call to a source. A panic in one request must not lock everybody out.
fn lib() -> MutexGuard<'static, Connection> { DB.lock().unwrap_or_else(|e| e.into_inner()) }

fn err(code: u16, m: impl ToString) -> Reply { (code, json!({ "error": m.to_string() })) }
fn oops(e: rusqlite::Error) -> Reply { eprintln!("library: {e}"); err(500, "The library could not do that") }
fn source_err(e: String) -> Reply { eprintln!("source: {e}"); err(502, e) }
fn done() -> Reply { (200, json!({ "ok": true })) }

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
    if src != "none" && (again || db::now() - t["checked"].as_i64().unwrap_or(0) > 3600) {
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

fn load_pages(id: i64, key: &str) -> Result<Pages, Reply> {
    let t = lib_title(id)?;
    let ch = chapter_sid(id, key)?;
    sources::pages(t["source"].as_str().unwrap_or(""), t["sid"].as_str().unwrap_or(""), &ch).map_err(source_err)
}

fn image_list(id: i64, key: &str, again: bool) -> Result<Arc<Vec<String>>, Reply> {
    let k = (id, key.to_string());
    if !again {
        // MangaDex page addresses work for 15 minutes.
        if let Some((_, l)) = PAGES.lock().unwrap().get(&k).filter(|(t, _)| t.elapsed() < Duration::from_secs(600)) { return Ok(l.clone()); }
    }
    let Pages::Images(l) = load_pages(id, key)? else { return Err(err(404, "This chapter is text")) };
    let l = Arc::new(l);
    let mut p = PAGES.lock().unwrap();
    p.retain(|_, (t, _)| t.elapsed() < Duration::from_secs(600));
    p.insert(k, (Instant::now(), l.clone()));
    Ok(l)
}

fn page_image(id: i64, key: &str, n: usize) -> Result<(Vec<u8>, &'static str), Reply> {
    let get = |again| image_list(id, key, again)?.get(n).ok_or_else(|| err(404, "No such page")).and_then(|u| sources::image(u).map_err(source_err));
    get(false).or_else(|e| if e.0 == 502 { get(true) } else { Err(e) })
}

fn cover(id: i64) -> Result<(Vec<u8>, &'static str), Reply> {
    let t = lib_title(id)?;
    let s = |k: &str| t[k].as_str().unwrap_or("").to_string();
    if s("cover").is_empty() { return Err(err(404, "No cover")); }
    sources::cover(&s("source"), &s("sid"), &s("cover")).map_err(source_err)
}

/// A file name from the browser, without anything that could leave the library folder.
fn safe_name(s: &str) -> String {
    let n: String = s.chars().map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { ' ' } else { c }).collect();
    let n = n.trim_matches([' ', '.']);
    // Linux allows 255 bytes. The ending stays, because it says what the file is.
    let (stem, end) = n.rsplit_once('.').filter(|(_, e)| e.len() < 6).map_or((n, String::new()), |(s, e)| (s, format!(".{e}")));
    format!("{}{end}", stem[..stem.floor_char_boundary(200)].trim())
}

fn upload(req: &mut Request, q: &HashMap<String, String>) -> Reply {
    let get = |k: &str| safe_name(q.get(k).map_or("", String::as_str));
    let (name, series) = (get("name"), get("title"));
    if name.is_empty() || !sources::FILES.contains(&sources::ext(Path::new(&name)).as_str()) { return err(400, "Use a CBZ, ZIP, EPUB, TXT or HTML file"); }
    let dir = if series.is_empty() { sources::books_dir() } else { sources::books_dir().join(&series) };
    let to = dir.join(&name);
    if to.exists() { return err(409, format!("{name} is already in the library")); }
    let part = dir.join(format!(".{name}.part"));
    let want = req.body_length().map(|n| n as u64);
    let mut save = || -> std::io::Result<u64> {
        fs::create_dir_all(&dir)?;
        let n = std::io::copy(&mut req.as_reader().take(MAX_UPLOAD + 1), &mut fs::File::create(&part)?)?;
        if want.is_some_and(|w| w != n) && n <= MAX_UPLOAD { return Err(std::io::Error::other("the connection closed before the end of the file")); }
        if n <= MAX_UPLOAD { fs::rename(&part, &to)?; }
        Ok(n)
    };
    match save() {
        Ok(n) if n <= MAX_UPLOAD => {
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

fn list(q: &HashMap<String, String>) -> Reply {
    let get = |k: &str| q.get(k).map_or("", String::as_str);
    let found = match sources::list(get("src"), get("what"), get("q"), get("page").parse().unwrap_or(0).min(300)) { Ok(f) => f, Err(e) => return source_err(e) };
    let mut c = lib();
    let mut save = || -> rusqlite::Result<Vec<Value>> {
        let t = c.transaction()?;
        let mut out = vec![];
        for f in &found {
            let id = db::upsert(&t, get("src"), f)?;
            let shelf: Option<String> = t.query_row("SELECT shelf FROM entry WHERE title=?", [id], |r| r.get(0)).optional()?;
            out.push(json!({ "id": id, "name": f.name, "author": f.author, "kind": f.kind, "cover": !f.cover.is_empty(), "shelf": shelf }));
        }
        t.commit()?;
        Ok(out)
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

fn api(req: &mut Request, path: &str, q: &HashMap<String, String>) -> Reply {
    let post = *req.method() == Method::Post;
    if post && path == "/api/upload" { return upload(req, q); }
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
        (false, ["sources"]) => (200, json!(sources::all())),
        (false, ["list"]) => list(q),
        (false, ["extensions"]) => suwayomi::extensions().map_or_else(source_err, |v| (200, v)),
        (true, ["extensions"]) => match owner(&env::var("EXTENSION_PASSWORD").unwrap_or_default(), s("password")) {
            Err(e) => e,
            Ok(()) => suwayomi::change(s("do"), s("id")).map_or_else(source_err, |_| done()),
        },
        (_, ["title", id, rest @ ..]) => {
            let Ok(id) = id.parse::<i64>() else { return err(404, "No such title") };
            if let Err(e) = lib_title(id) { return e; }
            let key = q.get("key").map_or("", String::as_str);
            let r = match (post, rest) {
                (false, []) => return title_view(id, q.contains_key("again")),
                (false, ["pages"]) => return match load_pages(id, key) {
                    Ok(Pages::Text(html)) => (200, json!({ "html": html })),
                    Ok(Pages::Images(l)) => { let n = l.len(); PAGES.lock().unwrap().insert((id, key.into()), (Instant::now(), Arc::new(l))); (200, json!({ "pages": n })) }
                    Err(e) => e,
                },
                (true, ["shelf"]) if ["", "watchlist", "reading", "completed"].contains(&s("shelf")) => db::shelve(&mut lib(), id, s("shelf")),
                (true, ["read"]) => {
                    let (Some(p), Some(n)) = (b["page"].as_i64(), b["pages"].as_i64()) else { return err(400, "No page") };
                    if n < 1 || !(0..n).contains(&p) { return err(400, "No such page"); }
                    if let Err(e) = chapter_sid(id, s("key")) { return e; }
                    db::read_page(&mut lib(), id, s("key"), p, n)
                }
                (true, ["mark"]) => {
                    let keys: Vec<&str> = b["keys"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                    db::mark(&mut lib(), id, &keys, b["done"] == true)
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

fn picture(req: Request, r: Result<(Vec<u8>, &'static str), Reply>, keep: &str) {
    let _ = match r {
        Ok((b, kind)) => req.respond(Response::from_data(b).with_header(header("Content-Type", kind)).with_header(header("Cache-Control", keep)).with_header(header("X-Content-Type-Options", "nosniff"))),
        Err((code, v)) => req.respond(Response::from_string(v.to_string()).with_status_code(code)),
    };
}

fn answer(mut req: Request) {
    let url = req.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    let q: HashMap<String, String> = query.split('&').filter(|p| !p.is_empty()).map(|p| p.split_once('=').unwrap_or((p, ""))).map(|(k, v)| (k.into(), text::unquote(&v.replace('+', " ")))).collect();
    if !path.starts_with("/api/") { return site(req, path); }
    // A page of another site cannot add this header, so it cannot change a library.
    let safe = *req.method() == Method::Get || req.headers().iter().any(|h| h.field.equiv("X-Omniread"));
    let r = if !safe { err(403, "Not from this page") } else if !matches!(req.method(), Method::Get | Method::Post) { err(405, "Not allowed") } else {
        let p: Vec<&str> = path.split('/').collect();
        if let ["", "api", "title", id, what @ ("cover" | "page")] = p[..] {
            let id = id.parse().unwrap_or(-1);
            if what == "cover" { return picture(req, cover(id), "private, max-age=604800"); }
            let n = q.get("n").and_then(|n| n.parse().ok()).unwrap_or(usize::MAX);
            return picture(req, page_image(id, q.get("key").map_or("", String::as_str), n), "private, max-age=86400");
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
    let mut res = Response::from_data(b).with_header(header("Content-Type", kind));
    for (k, v) in [("Cache-Control", "no-cache"), ("X-Content-Type-Options", "nosniff"), ("X-Frame-Options", "DENY"), ("Referrer-Policy", "no-referrer"),
        ("Content-Security-Policy", "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'")] {
        res.add_header(header(k, v));
    }
    let _ = req.respond(res);
}

/// Finds the source of an imported title: the same name (or another known name of it) at MangaDex or an extension.
fn find_source(id: i64, name: &str) -> Result<bool, String> {
    let want = sources::plain(name);
    let mut failed = None;
    for s in sources::all() {
        let src = s["id"].as_str().unwrap_or("");
        if src == "pg" { continue; } // books share names too often
        let l = match sources::list(src, "search", name, 0) { Ok(l) => l, Err(e) => { failed = Some(e); continue } };
        let Some(f) = l.iter().find(|f| f.alts.iter().chain([&f.name]).any(|n| sources::plain(n) == want)) else { continue };
        let mut c = lib();
        let to = db::upsert(&c, src, f).map_err(|e| e.to_string())?;
        db::link(&mut c, id, to).map_err(|e| e.to_string())?;
        drop(c);
        return refresh(to, src, &f.sid).map(|_| true);
    }
    failed.map_or(Ok(false), Err)
}

/// Looks for new chapters of every title on a shelf, one title at a time.
fn watch() {
    loop {
        let next: Option<(i64, String, String, String)> = lib().query_row(
            "SELECT id, source, sid, name FROM title t WHERE EXISTS(SELECT 1 FROM entry WHERE title=t.id)
             AND checked < CASE source WHEN 'none' THEN ?1-86400 WHEN 'pg' THEN 1 ELSE ?1-?2 END ORDER BY checked LIMIT 1",
            params![db::now(), RECHECK], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional().unwrap_or(None);
        let Some((id, src, sid, name)) = next else { thread::sleep(Duration::from_secs(20)); continue };
        // Written first: a title that fails is not tried again and again, but in one hour.
        let _ = lib().execute("UPDATE title SET checked=? WHERE id=?", params![db::now() - if src == "none" { 0 } else { RECHECK - 3600 }, id]);
        let r = if src == "none" { find_source(id, &name).map(|_| ()) } else { refresh(id, &src, &sid) };
        if let Err(e) = r {
            eprintln!("check {name}: {e}");
            if src == "none" { let _ = lib().execute("UPDATE title SET checked=? WHERE id=?", params![db::now() - 86400 + 3600, id]); }
        }
        // Titles that were only looked at in search results do not stay.
        let _ = lib().execute("DELETE FROM title WHERE seen<? AND id NOT IN (SELECT title FROM entry) AND id NOT IN (SELECT title FROM progress)", [db::now() - 30 * 86400]);
        thread::sleep(Duration::from_secs(1));
    }
}

fn main() {
    drop(lib());
    let addr = env::var("ADDR").unwrap_or("0.0.0.0:80".into());
    let server = Arc::new(Server::http(&addr).unwrap_or_else(|e| { eprintln!("cannot listen on {addr}: {e}"); process::exit(1) }));
    println!("omniread listening on {addr}");
    // Pictures come through here, so many requests wait for a source at one time.
    for _ in 0..32 {
        let s = server.clone();
        thread::spawn(move || loop {
            if let Ok(r) = s.recv() { let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| answer(r))); }
        });
    }
    watch()
}

#[cfg(test)]
mod tests {
    #[test]
    fn extensions_need_the_password() {
        assert!(super::owner("", "").is_err());
        assert!(super::owner("right", "wrong").is_err());
        assert!(super::owner("right", "right").is_ok());
    }
    #[test]
    fn upload_names_stay_in_the_folder() {
        for (a, b) in [("../../etc/x.cbz", "etc x.cbz"), ("..", ""), ("C:\\a\\b.epub", "C  a b.epub"), (".hidden.txt", "hidden.txt"), ("Nova 01.cbz", "Nova 01.cbz"), (&format!("{}.cbz", "\u{6f2b}".repeat(90)), &format!("{}.cbz", "\u{6f2b}".repeat(66)))] { assert_eq!(super::safe_name(a), b); }
    }
}
