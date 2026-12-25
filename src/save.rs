// Saved chapters: a queue in the library, one download at a time, and one CBZ in SAVED_DIR for each chapter.
// A row in the table "saved" waits, is done, or failed. The queue is in the library, so it goes on after a restart.
use crate::{lib, safe_name, sources::{self, Pages, Res}, Reply};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{env, fs, io::Write, panic::{catch_unwind, AssertUnwindSafe}, path::{Path, PathBuf}, process::Command, sync::{Mutex, OnceLock}, thread, time::Duration};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

const TRIES: u32 = 4; // for each page
const BREAKS: u32 = 30; // that a source may ask for in one chapter
const PAUSE: Duration = if cfg!(test) { Duration::from_millis(10) } else { Duration::from_secs(5) };
const KEEP_FREE: u64 = 5 << 30; // other apps use the same drive

static WORKER: OnceLock<thread::Thread> = OnceLock::new();
/// The download that runs now: row, page, pages, and if the source asked for a break.
static NOW: Mutex<(i64, usize, usize, bool)> = Mutex::new((0, 0, 0, false));

fn dir() -> PathBuf { env::var("SAVED_DIR").unwrap_or("saved".into()).into() }
/// One download at a time, so one name is enough, and a download that broke off leaves at most this file.
fn part() -> PathBuf { dir().join(".part") }
fn limit_gb() -> f64 { env::var("SAVE_LIMIT_GB").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(200.0) }
fn limit() -> u64 { (limit_gb() * (1u64 << 30) as f64) as u64 }
fn full() -> String { format!("The saved chapters are at their limit of {} GB. Remove some, or set a higher SAVE_LIMIT_GB", limit_gb()) }
fn used(c: &Connection) -> rusqlite::Result<u64> { c.query_row("SELECT coalesce(sum(bytes),0) FROM saved", [], |r| r.get(0)) }

/// Books of Project Gutenberg and own files are on the server already.
fn possible(src: &str) -> bool { !["my", "pg", "none"].contains(&src) }

/// The saved chapters of a title and those in the queue, by chapter key. Null: this title needs no saving.
pub fn view(c: &Connection, id: i64, src: &str) -> rusqlite::Result<Value> {
    if !possible(src) { return Ok(Value::Null); }
    let now = *NOW.lock().unwrap();
    let mut q = c.prepare("SELECT key, state, error, id FROM saved WHERE title=?")?;
    let l = q.query_map([id], |r| {
        let mut v = json!({ "state": r.get::<_, String>(1)?, "error": r.get::<_, String>(2)? });
        if r.get::<_, i64>(3)? == now.0 { v["page"] = json!(now.1); v["pages"] = json!(now.2); v["rest"] = json!(now.3); }
        Ok((r.get::<_, String>(0)?, v))
    })?;
    l.collect::<rusqlite::Result<serde_json::Map<_, _>>>().map(Value::Object)
}

/// All titles with saved chapters, for the More page.
pub fn all(c: &Connection) -> rusqlite::Result<Value> {
    let l = c.prepare("SELECT t.id, t.name, count(*), sum(s.bytes) FROM saved s JOIN title t ON t.id=s.title WHERE s.state='done' GROUP BY t.id ORDER BY 4 DESC")?
        .query_map([], |r| Ok(json!({ "id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?, "count": r.get::<_, i64>(2)?, "bytes": r.get::<_, i64>(3)? })))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({ "titles": l, "used": used(c)?, "limit": limit() }))
}

/// Puts chapters in the queue, in reading order. One that failed gets a new try; one that is saved stays as it is.
pub fn add(id: i64, src: &str, keys: &[&str]) -> Result<(), Reply> {
    if !possible(src) { return Err(crate::err(400, "This title is on the server already")); }
    let c = lib();
    if used(&c).map_err(crate::oops)? >= limit() { return Err(crate::err(409, full())); }
    c.execute("INSERT INTO saved(title,key,state) SELECT title,key,'wait' FROM chapter WHERE title=? AND key IN (SELECT value FROM json_each(?)) ORDER BY ord
        ON CONFLICT(title,key) DO UPDATE SET state='wait', error='' WHERE state='fail'", params![id, json!(keys).to_string()]).map_err(crate::oops)?;
    if let Some(t) = WORKER.get() { t.unpark(); }
    Ok(())
}

/// Takes the chapters of a title that still wait out of the queue. A download that runs stops at its next page.
pub fn stop(id: i64) -> rusqlite::Result<()> { lib().execute("DELETE FROM saved WHERE title=? AND state='wait'", [id]).map(|_| ()) }

/// Removes one chapter: its file, or its place in the queue.
pub fn remove(id: i64, key: &str) -> Result<(), Reply> {
    let c = lib();
    if let Some(f) = path(&c, id, key).map_err(crate::oops)? {
        if let Err(e) = fs::remove_file(&f) {
            if e.kind() != std::io::ErrorKind::NotFound { eprintln!("remove {}: {e}", f.display()); return Err(crate::err(500, "The server could not remove the file")); }
        }
        if let Some(d) = f.parent() { let _ = fs::remove_dir(d); } // works only on an empty folder
    }
    c.execute("DELETE FROM saved WHERE title=? AND key=?", params![id, key]).map_err(crate::oops)?;
    crate::forget_pages(id, key);
    Ok(())
}

fn path(c: &Connection, id: i64, key: &str) -> rusqlite::Result<Option<PathBuf>> {
    let f: Option<String> = c.query_row("SELECT file FROM saved WHERE title=? AND key=? AND state='done'", params![id, key], |r| r.get(0)).optional()?;
    Ok(f.map(|f| dir().join(f)))
}

/// The pages of a saved chapter. None: it is not saved, or its file does not open, so the source is asked.
pub fn pages(id: i64, key: &str) -> Option<Vec<String>> {
    let f = path(&lib(), id, key).ok()??;
    sources::files(&f).inspect_err(|e| eprintln!("saved chapter: {e}")).ok().filter(|l| !l.is_empty())
}

/// Folder and file name from names that a source gave. The numbers keep two titles or chapters with one name apart.
fn file_name(title: i64, name: &str, row: i64, chapter: &str) -> String {
    format!("{}/{}", format!("{} [{title}]", safe_name(name)).trim(), format!("{} [{row}].cbz", safe_name(chapter)).trim())
}

struct Row { id: i64, title: i64, key: String, name: String, src: String, sid: String, ch: Option<String>, label: String }

fn next(c: &Connection) -> rusqlite::Result<Option<Row>> {
    c.query_row("SELECT s.id, t.id, s.key, t.name, t.source, t.sid, c.sid, iif(c.num IS NULL, c.name, 'Chapter '||s.key) FROM saved s JOIN title t ON t.id=s.title
        LEFT JOIN chapter c ON c.title=s.title AND c.key=s.key WHERE s.state='wait' ORDER BY s.id LIMIT 1", [], |r| Ok(Row { id: r.get(0)?, title: r.get(1)?, key: r.get(2)?,
        name: r.get(3)?, src: r.get(4)?, sid: r.get(5)?, ch: r.get(6)?, label: r.get::<_, Option<String>>(7)?.unwrap_or_default() })).optional()
}

fn wanted(id: i64) -> bool { lib().query_row("SELECT EXISTS(SELECT 1 FROM saved WHERE id=?)", [id], |r| r.get(0)).unwrap_or(false) }

/// The size that is free on the drive of this folder, from the last line of `df`: it is the number before the "19%".
fn free(d: &Path) -> Res<u64> {
    let o = Command::new("df").arg("-Pk").arg(d).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    free_in(&o).ok_or("The server could not see how much space is free".into())
}
fn free_in(df: &str) -> Option<u64> {
    let w: Vec<&str> = df.lines().last()?.split_whitespace().collect();
    let at = w.iter().rposition(|x| x.strip_suffix('%').is_some_and(|n| n.parse::<u8>().is_ok()))?;
    Some(w.get(at.checked_sub(1)?)?.parse::<u64>().ok()? * 1024)
}

/// Asks until there is an answer. A break that the source asks for is waited out and is not a failed try.
/// `ask` gets the number of failed tries.
fn patient<T>(id: i64, breaks: &mut u32, mut ask: impl FnMut(u32) -> Res<T>) -> Res<T> {
    let mut failed = 0;
    loop {
        if !wanted(id) { return Err("Stopped".into()); }
        let e = match ask(failed) { Ok(v) => return Ok(v), Err(e) => e };
        let rest = sources::break_of(&e);
        if rest.is_some() { *breaks += 1 } else { failed += 1 }
        if failed >= TRIES || *breaks > BREAKS { return Err(e); }
        NOW.lock().unwrap().3 = rest.is_some();
        let mut left = rest.map_or(PAUSE * failed, |r| r + PAUSE / 5);
        while !left.is_zero() && wanted(id) { let step = left.min(Duration::from_secs(2)); thread::sleep(step); left -= step; }
        NOW.lock().unwrap().3 = false;
    }
}

/// Calls to one host wait for their turn, so a long chapter does not flood it.
fn turn(url: &str) {
    static NEXT: Mutex<Option<std::collections::HashMap<String, std::time::Instant>>> = Mutex::new(None);
    let at = {
        let mut n = NEXT.lock().unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        let next = n.get_or_insert_default().entry(url.split('/').nth(2).unwrap_or("").into()).or_insert(now);
        let at = (*next).max(now);
        *next = at + Duration::from_millis(400);
        at
    };
    thread::sleep(at.saturating_duration_since(std::time::Instant::now()));
}

/// Writes all pages of a chapter to the part file and gives its size.
fn download(r: &Row) -> Res<u64> {
    let disk = |e: &dyn std::fmt::Display| { eprintln!("saved chapters: {e}"); "The server could not write to the folder for saved chapters".to_string() };
    let room = limit().saturating_sub(used(&lib()).map_err(|e| disk(&e))?);
    if room == 0 { return Err(full()); }
    fs::create_dir_all(dir()).map_err(|e| disk(&e))?;
    if free(&dir())? < KEEP_FREE { return Err("The hard drive of the server is almost full".into()); }
    let ch = r.ch.as_deref().ok_or("This chapter is not at the source any more")?;
    let list = || match sources::pages(&r.src, &r.sid, ch)? { Pages::Images(l) if !l.is_empty() => Ok(l), _ => Err("The source has no pages for this chapter now".to_string()) };
    let mut breaks = 0;
    let mut urls = patient(r.id, &mut breaks, |_| list())?;
    let (total, mut size) = (urls.len(), 0);
    let mut z = ZipWriter::new(fs::File::create(part()).map_err(|e| disk(&e))?);
    for n in 0..total {
        *NOW.lock().unwrap() = (r.id, n + 1, total, false);
        let (b, kind) = patient(r.id, &mut breaks, |failed| {
            // Page addresses can expire, so a new try gets new ones.
            if failed > 0 { if let Some(l) = list().ok().filter(|l| l.len() == total) { urls = l; } }
            turn(&urls[n]);
            sources::image(&urls[n])
        }).map_err(|e| format!("Page {} did not load: {e}", n + 1))?;
        size += b.len() as u64;
        if size > room { return Err(full()); }
        let end = match kind.trim_start_matches("image/") { "jpeg" => "jpg", k => k };
        // Pictures are packed already.
        z.start_file(format!("{:04}.{end}", n + 1), SimpleFileOptions::default().compression_method(CompressionMethod::Stored)).map_err(|e| disk(&e))?;
        z.write_all(&b).map_err(|e| disk(&e))?;
    }
    let f = z.finish().map_err(|e| disk(&e))?;
    f.sync_all().and_then(|_| f.metadata()).map(|m| m.len()).map_err(|e| disk(&e))
}

/// The part file gets its name only when the chapter is complete and still wanted.
fn finish(r: &Row, got: Res<u64>) -> rusqlite::Result<()> {
    *NOW.lock().unwrap() = Default::default();
    let c = lib(); // held to the end, so nobody can remove the chapter between the two steps
    let there: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM saved WHERE id=?)", [r.id], |r| r.get(0))?;
    let file = file_name(r.title, &r.name, r.id, &r.label);
    let got = got.and_then(|n| {
        let to = dir().join(&file);
        if there { fs::create_dir_all(to.parent().unwrap_or(&to)).and_then(|_| fs::rename(part(), &to)).map_err(|e| { eprintln!("save {file}: {e}"); "The server could not save the file".to_string() })?; }
        Ok(n)
    });
    match got {
        Ok(n) => { c.execute("UPDATE saved SET state='done', error='', file=?, bytes=? WHERE id=?", params![file, n, r.id])?; }
        Err(e) => {
            if there { eprintln!("save {file}: {e}"); }
            c.execute("UPDATE saved SET state='fail', error=? WHERE id=?", params![e, r.id])?;
        }
    }
    let _ = fs::remove_file(part());
    drop(c);
    crate::forget_pages(r.title, &r.key);
    Ok(())
}

/// Saves the next chapter of the queue. False: the queue is empty.
fn step() -> rusqlite::Result<bool> {
    let Some(r) = next(&lib())? else { return Ok(false) };
    let got = catch_unwind(AssertUnwindSafe(|| download(&r))).unwrap_or_else(|_| Err("The server could not save this chapter".into()));
    finish(&r, got).map(|_| true)
}

pub fn work() {
    let _ = WORKER.set(thread::current());
    loop {
        match step() {
            Ok(true) => {}
            Ok(false) => thread::park(),
            // The library does not take the answer: without a long pause, the same chapter would load again and again.
            Err(e) => { eprintln!("saved chapters: {e}"); thread::sleep(Duration::from_secs(600)); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{sources::{Chap, Found}, page_image};
    use std::{collections::HashMap, sync::{LazyLock, MutexGuard}};
    use tiny_http::{Header, Response, Server};

    const PNG: &[u8] = b"\x89PNG not a real picture";
    type Answers = HashMap<String, Vec<u16>>;
    /// What the fake source answers for an address before it answers well (0 = never well), and all questions for pictures.
    static BAD: LazyLock<Mutex<(Answers, Vec<String>)>> = LazyLock::new(Default::default);

    /// The real library, queue and folder, below a temporary folder, and a fake extension server with 3 pages in each chapter.
    /// The tests take turns, because there is one queue.
    fn setup() -> MutexGuard<'static, ()> {
        static ONE: Mutex<()> = Mutex::new(());
        static START: LazyLock<()> = LazyLock::new(|| {
            let s = Server::http("127.0.0.1:0").unwrap();
            let d = env::temp_dir().join("omniread-save-test");
            let _ = fs::remove_dir_all(&d); // of the last run
            for (k, v) in [("DATA_DIR", d.join("data")), ("SAVED_DIR", d.join("saved")), ("SUWAYOMI_URL", format!("http://{}", s.server_addr()).into())] { env::set_var(k, v); }
            thread::spawn(move || for mut r in s.incoming_requests() {
                let url = r.url().to_string();
                if url == "/api/graphql" {
                    let q: Value = serde_json::from_reader(r.as_reader()).unwrap();
                    let l: Vec<String> = (0..3).map(|p| format!("/{}/{p}", q["variables"]["n"])).collect();
                    let _ = r.respond(Response::from_string(json!({ "data": { "fetchChapterPages": { "pages": l } } }).to_string()));
                    continue;
                }
                let mut b = BAD.lock().unwrap();
                b.1.push(url.clone());
                let code = b.0.get_mut(&url).map_or(200, |l| match l[..] { [] => 200, [0, ..] => 404, _ => l.remove(0) });
                let mut a = Response::from_data(PNG).with_status_code(code);
                if code == 429 { a.add_header(Header::from_bytes("Retry-After", "1").unwrap()); }
                let _ = r.respond(a);
            });
        });
        let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        LazyLock::force(&START);
        env::remove_var("SAVE_LIMIT_GB");
        *BAD.lock().unwrap() = Default::default();
        lib().execute("DELETE FROM saved", []).unwrap();
        one
    }
    /// A title with these chapters. Their pages are at /<sid>/<n>.
    fn title(name: &str, chapters: &[i64]) -> i64 {
        let id = crate::db::upsert(&lib(), "sw:1", &Found { sid: name.into(), name: name.into(), ..Default::default() }).unwrap();
        let l: Vec<Chap> = chapters.iter().map(|n| Chap { sid: n.to_string(), num: Some(*n as f64), ..Default::default() }).collect();
        crate::db::set_chapters(&mut lib(), id, &l).unwrap();
        id
    }
    fn bad(url: &str, codes: &[u16]) { BAD.lock().unwrap().0.insert(url.into(), codes.into()); }
    fn asked() -> Vec<String> { std::mem::take(&mut BAD.lock().unwrap().1) }
    fn state(id: i64, key: &str) -> Value { view(&lib(), id, "sw:1").unwrap()[key].clone() }
    fn on_disk(id: i64, key: &str) -> Option<PathBuf> { path(&lib(), id, key).unwrap().filter(|f| f.exists()) }

    #[test]
    fn the_queue_goes_on_after_a_restart() {
        let _one = setup();
        let id = title("Queue", &[11, 12]);
        assert!(add(id, "sw:1", &["12", "11", "no such chapter"]).is_ok());
        // The program stopped in the middle of a download: the rows still wait, and a half file is there.
        fs::create_dir_all(dir()).unwrap();
        fs::write(part(), "half").unwrap();
        bad("/11/1", &[500, 500, 429]); // two failed tries, then a break of one second
        assert!(step().unwrap() && state(id, "11")["state"] == "done" && state(id, "12")["state"] == "wait");
        assert_eq!(asked(), ["/11/0", "/11/1", "/11/1", "/11/1", "/11/1", "/11/2"]); // reading order, one after the other
        assert!(step().unwrap() && !step().unwrap());
        assert!(!part().exists());
        let f = on_disk(id, "12").unwrap();
        assert_eq!(used(&lib()).unwrap(), 2 * f.metadata().unwrap().len());
        let mut z = zip::ZipArchive::new(fs::File::open(f).unwrap()).unwrap();
        assert_eq!(z.file_names().collect::<Vec<_>>(), ["0001.png", "0002.png", "0003.png"]);
        assert_eq!(z.by_index(0).unwrap().compression(), CompressionMethod::Stored);
        // A chapter that is saved does not load again.
        assert!(add(id, "sw:1", &["11", "12"]).is_ok() && !step().unwrap());
    }

    #[test]
    fn a_failed_chapter_says_so_and_can_be_tried_again() {
        let _one = setup();
        let id = title("Fails", &[21, 22]);
        add(id, "sw:1", &["21", "22"]).unwrap_or_else(|e| panic!("{e:?}"));
        bad("/21/1", &[0]);
        while step().unwrap() {}
        assert_eq!(state(id, "21"), json!({ "state": "fail", "error": "Page 2 did not load: source did not answer: http status: 404" }));
        assert_eq!(asked().iter().filter(|u| *u == "/21/1").count(), TRIES as usize);
        assert!(state(id, "22")["state"] == "done" && on_disk(id, "21").is_none() && !part().exists());
        bad("/21/1", &[]);
        assert!(add(id, "sw:1", &["21"]).is_ok() && step().unwrap() && on_disk(id, "21").is_some());
        // Taken out of the queue: nothing loads.
        let id = title("Stopped", &[23, 24]);
        assert!(add(id, "sw:1", &["23", "24"]).is_ok() && remove(id, "23").is_ok() && stop(id).is_ok() && !step().unwrap());
    }

    #[test]
    fn the_reader_takes_the_saved_file_and_remove_takes_only_one() {
        let _one = setup();
        let id = title("Reader", &[31, 32]);
        assert_eq!(page_image(id, "31", 0).unwrap(), (PNG.to_vec(), "image/png"));
        add(id, "sw:1", &["31", "32"]).unwrap_or_else(|e| panic!("{e:?}"));
        while step().unwrap() {}
        asked();
        assert_eq!(page_image(id, "31", 2).unwrap(), (PNG.to_vec(), "image/png"));
        assert!(page_image(id, "31", 3).is_err() && asked().is_empty());
        let (a, b) = (on_disk(id, "31").unwrap(), on_disk(id, "32").unwrap());
        assert!(remove(id, "31").is_ok() && !a.exists() && b.exists() && state(id, "31").is_null());
        assert!(page_image(id, "31", 2).is_ok());
        assert_eq!(asked(), ["/31/2"]);
        // A saved file that is gone or damaged: the source has the page.
        fs::write(&b, "damaged").unwrap();
        assert!(page_image(id, "32", 1).is_ok());
        assert_eq!(asked(), ["/32/1"]);
        assert!(remove(id, "32").is_ok() && !b.parent().unwrap().exists());
    }

    #[test]
    fn the_size_limit_holds() {
        let _one = setup();
        let id = title("Limit", &[41]);
        add(id, "sw:1", &["41"]).unwrap_or_else(|e| panic!("{e:?}"));
        env::set_var("SAVE_LIMIT_GB", "0.00000004"); // 42 bytes: one page fits, two do not
        assert!(step().unwrap() && state(id, "41")["error"] == full() && !part().exists() && on_disk(id, "41").is_none());
        env::set_var("SAVE_LIMIT_GB", "0");
        assert_eq!(add(id, "sw:1", &["41"]).unwrap_err().0, 409);
        assert_eq!(add(id, "pg", &["41"]).unwrap_err().0, 400);
    }

    #[test]
    fn names_from_a_source_stay_in_the_folder() {
        for (t, c) in [("../../etc", "../x"), ("/etc/passwd", "C:\\x"), ("..", ""), ("a\0b\n|?*<>\"", "."), (&"\u{6f2b}".repeat(300), &"x".repeat(999))] {
            let f = file_name(7, t, 9, c);
            let l: Vec<_> = Path::new(&f).components().collect();
            assert!(l.len() == 2 && l.iter().all(|p| matches!(p, std::path::Component::Normal(n) if n.len() < 250)), "{f}");
            assert!(f.ends_with("[9].cbz") && !f.contains(|c: char| c.is_control() || "\\:*?\"<>|".contains(c)), "{f}");
        }
        assert_eq!(file_name(7, "Nova: One", 9, "Chapter 1.5"), "Nova  One [7]/Chapter 1.5 [9].cbz");
    }

    #[test]
    fn free_space_comes_from_df() {
        assert_eq!(free_in("Filesystem           1024-blocks    Used Available Capacity Mounted on\n/dev/sdb2 3750000000 680000000 2900000000  19% /saved\n"), Some(2900000000 * 1024));
        assert_eq!(free_in("Filesystem           1024-blocks    Used Available Capacity Mounted on\nC:/Program Files/Git 100 40 60  40% /saved\n"), Some(60 * 1024));
        assert_eq!(free_in(""), None);
    }
}
