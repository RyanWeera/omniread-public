// Where titles come from. Every source answers the same four questions: list, details, chapters, pages.
//   md  MangaDex   pg  Project Gutenberg   my  files in BOOKS_DIR   sw:<id>  a Suwayomi extension (suwayomi.rs)
use crate::{suwayomi, text};
use serde_json::{json, Value};
use std::{collections::HashMap, env, fs, path::{Path, PathBuf}, sync::{LazyLock, Mutex}, time::{Duration, Instant}};

pub type Res<T> = Result<T, String>;

#[derive(Default, Clone, Debug)]
pub struct Found { pub sid: String, pub name: String, pub cover: String, pub descr: String, pub author: String, pub status: String, pub kind: String, pub alts: Vec<String> }

#[derive(Default, Clone, Debug)]
pub struct Chap { pub sid: String, pub num: Option<f64>, pub name: String, pub grp: String, pub at: String }

impl Chap {
    /// Progress is kept by chapter number, so it survives a change of source.
    pub fn key(&self) -> String { self.num.map_or_else(|| format!("id:{}", self.sid), |n| n.to_string()) }
}

pub enum Pages { Images(Vec<String>), Text(String) }

/// A name without case, spaces and punctuation, to compare titles.
pub fn plain(s: &str) -> String { s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect() }

pub fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

pub static WEB: LazyLock<ureq::Agent> = LazyLock::new(|| ureq::Agent::config_builder()
    .timeout_global(Some(Duration::from_secs(45))).timeout_connect(Some(Duration::from_secs(10)))
    .user_agent("omniread/0.1 (self-hosted reader)").build().into());

pub fn bytes(url: &str, max: u64) -> Res<Vec<u8>> {
    fetch(url, max)
}

const BREAK: &str = "source asks for a break of ";
/// The time in an error of `fetch` that asks for a break.
pub fn break_of(e: &str) -> Option<Duration> { e.strip_prefix(BREAK)?.split(' ').next()?.parse().ok().map(Duration::from_secs) }

/// A site that answers 429, or 503 with Retry-After, gets no more questions until its time is over: a short wait is
/// waited out here, a long one is an error at once.
pub fn fetch(url: &str, max: u64) -> Res<Vec<u8>> {
    static REST: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Default::default);
    let host = url.split('/').nth(2).unwrap_or("");
    let left = REST.lock().unwrap().get(host).map_or(Duration::ZERO, |t| t.saturating_duration_since(Instant::now()));
    if left > Duration::from_secs(10) { return Err(format!("{BREAK}{} seconds", left.as_secs() + 1)); }
    std::thread::sleep(left);
    // A public address must not lead on to a plain one, such as a device in the home network.
    let get = WEB.get(url).config().http_status_as_error(false).https_only(url.starts_with("https:")).build();
    let mut r = get.call().map_err(|e| format!("source did not answer: {e}"))?;
    let code = r.status().as_u16();
    let after = r.headers().get("Retry-After").and_then(|v| v.to_str().ok());
    if code == 429 || code == 503 && after.is_some() {
        // Without a number of seconds (none, or a date): half a minute.
        let wait = after.and_then(|v| v.trim().parse().ok()).unwrap_or(30).min(3600);
        REST.lock().unwrap().insert(host.into(), Instant::now() + Duration::from_secs(wait));
        return Err(format!("{BREAK}{wait} seconds"));
    }
    if code >= 400 { return Err(format!("source did not answer: http status: {code}")); }
    r.body_mut().with_config().limit(max).read_to_vec().map_err(|e| format!("source stopped answering: {e}"))
}

fn text_of(url: &str) -> Res<String> { Ok(String::from_utf8_lossy(&bytes(url, 40 << 20)?).into_owned()) }

pub fn s(v: &Value) -> String { v.as_str().unwrap_or_default().to_string() }

// ---- MangaDex ----

const MD: &str = "https://api.mangadex.org";

/// MangaDex allows 5 calls a second for one address, so calls wait for their turn.
fn md(path: &str) -> Res<Value> {
    static NEXT: Mutex<Option<Instant>> = Mutex::new(None);
    let at = {
        let mut n = NEXT.lock().unwrap();
        let at = n.unwrap_or_else(Instant::now).max(Instant::now());
        *n = Some(at + Duration::from_millis(250));
        at
    };
    std::thread::sleep(at.saturating_duration_since(Instant::now()));
    serde_json::from_str(&text_of(&format!("{MD}{path}"))?).map_err(|e| e.to_string())
}

fn md_name(a: &Value) -> String {
    let t = &a["title"];
    let en = || a["altTitles"].as_array()?.iter().find_map(|x| x["en"].as_str());
    t["en"].as_str().or_else(en).or_else(|| t.as_object()?.values().next()?.as_str()).unwrap_or("Untitled").to_string()
}

fn md_found(m: &Value) -> Found {
    let (a, id) = (&m["attributes"], s(&m["id"]));
    let rel = |k: &'static str| m["relationships"].as_array().into_iter().flatten().filter(move |r| r["type"] == k);
    let mut authors: Vec<String> = rel("author").chain(rel("artist")).map(|r| s(&r["attributes"]["name"])).filter(|n| !n.is_empty()).collect();
    let mut seen = std::collections::HashSet::new();
    authors.retain(|n| seen.insert(n.clone()));
    let strip = a["tags"].as_array().into_iter().flatten().any(|t| t["attributes"]["name"]["en"] == "Long Strip");
    Found {
        cover: rel("cover_art").find_map(|r| r["attributes"]["fileName"].as_str()).map(|f| format!("https://uploads.mangadex.org/covers/{id}/{f}.512.jpg")).unwrap_or_default(),
        name: md_name(a), descr: s(&a["description"]["en"]), author: authors.join(", "), status: s(&a["status"]),
        kind: match a["originalLanguage"].as_str() { Some("ja") if !strip => "Manga", Some("ko") => "Manhwa", Some("zh" | "zh-hk") => "Manhua", _ if strip => "Webtoon", _ => "Comic" }.into(),
        alts: a["altTitles"].as_array().into_iter().flatten().chain([&a["title"]]).filter_map(Value::as_object).flat_map(|o| o.values()).map(s).collect(),
        sid: id,
    }
}

const MD_INC: &str = "includes[]=cover_art&includes[]=author&includes[]=artist";

fn md_list(what: &str, q: &str, page: u32) -> Res<Vec<Found>> {
    let by = match what { "search" => format!("title={}&order[relevance]=desc", enc(q)), "latest" => "order[latestUploadedChapter]=desc".into(), _ => "order[followedCount]=desc".into() };
    md_ask(&format!("offset={}&hasAvailableChapters=true&availableTranslatedLanguage[]=en&{by}", page * 30))
}

/// Every work with this name, also one without chapters: its cover is there all the same.
pub fn md_works(name: &str) -> Res<Vec<Found>> { md_ask(&format!("title={}&order[relevance]=desc", enc(name))) }

fn md_ask(by: &str) -> Res<Vec<Found>> {
    let v = md(&format!("/manga?limit=30&{MD_INC}&contentRating[]=safe&contentRating[]=suggestive&{by}"))?;
    Ok(v["data"].as_array().into_iter().flatten().map(md_found).collect())
}

fn md_chapters(sid: &str) -> Res<Vec<Chap>> {
    let mut out: Vec<Chap> = vec![];
    for off in (0..).step_by(500) {
        let v = md(&format!("/manga/{sid}/feed?translatedLanguage[]=en&limit=500&offset={off}&order[chapter]=asc&order[createdAt]=asc&includes[]=scanlation_group\
            &includeExternalUrl=0&includeEmptyPages=0&includeFuturePublishAt=0&contentRating[]=safe&contentRating[]=suggestive"))?;
        for c in v["data"].as_array().into_iter().flatten() {
            let a = &c["attributes"];
            out.push(Chap {
                sid: s(&c["id"]), num: a["chapter"].as_str().and_then(|n| n.parse().ok()), name: s(&a["title"]), at: s(&a["publishAt"]).chars().take(10).collect(),
                grp: c["relationships"].as_array().into_iter().flatten().filter_map(|r| r["attributes"]["name"].as_str()).collect::<Vec<_>>().join(", "),
            });
        }
        if off + 500 >= v["total"].as_u64().unwrap_or(0) { break; }
    }
    Ok(out)
}

fn md_pages(sid: &str) -> Res<Vec<String>> {
    let v = md(&format!("/at-home/server/{sid}"))?;
    let (base, hash) = (s(&v["baseUrl"]), s(&v["chapter"]["hash"]));
    Ok(v["chapter"]["data"].as_array().into_iter().flatten().map(|f| format!("{base}/data/{hash}/{}", s(f))).collect())
}

/// MangaDex asks readers to report how its volunteer image servers did. One worker sends the reports, so a slow report
/// address never holds up a page; when the queue is full, reports are dropped.
fn md_report(url: &str, ok: bool, size: usize, t: Instant) {
    static QUEUE: LazyLock<std::sync::mpsc::SyncSender<String>> = LazyLock::new(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<String>(64);
        std::thread::spawn(move || for body in rx { let _ = WEB.post("https://api.mangadex.network/report").header("Content-Type", "application/json").send(&body); });
        tx
    });
    if url.contains("mangadex.org") { return; }
    let _ = QUEUE.try_send(json!({ "url": url, "success": ok, "bytes": size, "duration": t.elapsed().as_millis() as u64, "cached": false }).to_string());
}

// ---- Project Gutenberg ----

const PG: &str = "https://www.gutenberg.org";

pub fn between<'a>(s: &'a str, a: &str, b: &str) -> Option<&'a str> { s.split_once(a)?.1.split_once(b).map(|x| x.0) }

fn pg_entries(xml: &str) -> Vec<Found> {
    xml.split("<entry>").skip(1).filter_map(|e| {
        let id = between(e, "<id>", "</id>")?.strip_prefix(&format!("{PG}/ebooks/"))?.strip_suffix(".opds")?;
        if !id.bytes().all(|b| b.is_ascii_digit()) { return None; }
        Some(Found { sid: id.into(), name: text::words(between(e, "<title>", "</title>")?), author: between(e, "<content type=\"text\">", "</content>").map(text::words).unwrap_or_default(),
            cover: format!("{PG}/cache/epub/{id}/pg{id}.cover.medium.jpg"), kind: "Story".into(), ..Default::default() })
    }).collect()
}

fn pg_list(what: &str, q: &str, page: u32) -> Res<Vec<Found>> {
    let by = match what { "search" => format!("query={}", enc(&format!("{q} l.en"))), "latest" => "query=l.en&sort_order=release_date".into(), _ => "query=l.en&sort_order=downloads".into() };
    text_of(&format!("{PG}/ebooks/search.opds/?{by}&start_index={}", page * 25 + 1)).map(|x| pg_entries(&x))
}

/// "Wells, H. G. (Herbert George), 1866-1946" is "H. G. Wells".
fn pg_author(s: &str) -> String {
    let p: Vec<&str> = s.split(", ").filter(|p| !p.contains(|c: char| c.is_ascii_digit())).map(|p| p.split(" (").next().unwrap_or(p)).collect();
    match p[..] { [last, first, ..] => format!("{first} {last}"), _ => p.concat() }
}

fn pg_details(sid: &str) -> Res<Found> {
    let x = text_of(&format!("{PG}/ebooks/{sid}.opds"))?;
    let e = between(&x, "<entry>", "</entry>").ok_or("This book is not there")?;
    let field = |k: &str| e.split("<p>").map(|p| text::words(p.split("</p>").next().unwrap_or(""))).find_map(|p| p.strip_prefix(k).map(|v| { let v = v.trim(); v.strip_prefix('"').and_then(|m| m.strip_suffix('"')).filter(|m| !m.contains('"')).unwrap_or(v).to_string() })).unwrap_or_default();
    Ok(Found { sid: sid.into(), name: text::words(between(e, "<title>", "</title>").unwrap_or("Untitled")), author: pg_author(&field("Author:")), descr: field("Summary:"),
        status: "completed".into(), kind: "Story".into(), cover: format!("{PG}/cache/epub/{sid}/pg{sid}.cover.medium.jpg"), alts: vec![] })
}

/// The book is one web page. It is kept on disk, so Gutenberg is asked once.
fn pg_book(sid: &str) -> Res<Vec<text::Section>> {
    let f = data_dir().join(format!("text/{sid}.html"));
    let html = match fs::read_to_string(&f) {
        Ok(h) => h,
        Err(_) => {
            let h = text_of(&format!("{PG}/ebooks/{sid}.html.images"))?;
            fs::create_dir_all(f.parent().unwrap()).and_then(|_| fs::write(&f, &h)).map_err(|e| e.to_string())?;
            h
        }
    };
    Ok(text::gutenberg(&html))
}

fn numbered(list: Vec<text::Section>) -> Vec<Chap> {
    list.into_iter().enumerate().map(|(i, (name, _))| Chap { sid: i.to_string(), num: Some(i as f64 + 1.0), name, ..Default::default() }).collect()
}

// ---- Own files: BOOKS_DIR/<title>/<chapter>.cbz, or one file per title ----

pub fn data_dir() -> PathBuf { env::var("DATA_DIR").unwrap_or("data".into()).into() }
pub fn books_dir() -> PathBuf { env::var("BOOKS_DIR").unwrap_or("books".into()).into() }

pub const FILES: [&str; 6] = ["cbz", "zip", "epub", "txt", "html", "htm"];

pub fn ext(p: &Path) -> String { p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase() }

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.') && (dir.join(n).is_dir() || FILES.contains(&ext(Path::new(n)).as_str()))).collect();
    v.sort_by_cached_key(|n| natural(n));
    v
}

/// Sort key that puts "Chapter 2" before "Chapter 10".
fn natural(s: &str) -> String {
    let (mut out, mut num) = (String::new(), String::new());
    for c in s.to_lowercase().chars().chain(['\0']) {
        if c.is_ascii_digit() { num.push(c); continue; }
        if !num.is_empty() { out.push_str(&format!("{num:0>12}")); num.clear(); }
        out.push(c);
    }
    out
}

/// The chapter number in a file name: after "ch", "chapter", "c" or "#", or else the last number.
pub fn number(name: &str) -> Option<f64> {
    let l = name.to_lowercase();
    let mut last = None;
    let mut i = 0;
    while i < l.len() {
        let len = l[i..].bytes().take_while(|b| b.is_ascii_digit() || *b == b'.').count();
        if len == 0 { i += l[i..].chars().next().map_or(1, char::len_utf8); continue; }
        if let Ok(n) = l[i..i + len].trim_matches('.').parse::<f64>() {
            let before = l[..i].trim_end_matches([' ', '.', '_', '-']);
            if before.ends_with("chapter") || before.ends_with("ch") || before.ends_with('#') || before.strip_suffix('c').is_some_and(|b| !b.ends_with(char::is_alphabetic)) { return Some(n); }
            last = Some(n);
        }
        i += len;
    }
    last
}

fn my_list(q: &str) -> Vec<Found> {
    let q = plain(q);
    names(&books_dir()).into_iter().filter(|n| plain(n).contains(&q)).map(|n| {
        let p = books_dir().join(&n);
        let first = if p.is_dir() { names(&p).first().map(|f| p.join(f)) } else { Some(p.clone()) };
        // An EPUB is not opened here: that would unpack every book for each search.
        let story = first.is_some_and(|f| ext(&f) == "epub" || !pictures(&f).is_ok_and(|l| !l.is_empty()));
        Found { name: if p.is_dir() { n.clone() } else { Path::new(&n).file_stem().unwrap_or_default().to_string_lossy().into_owned() },
            cover: "first page".into(), kind: if story { "Story" } else { "Comic" }.into(), sid: n, ..Default::default() }
    }).collect()
}

fn my_chapters(sid: &str) -> Res<Vec<Chap>> {
    let p = books_dir().join(sid);
    if !p.is_dir() {
        if !p.exists() { return Err("This file is no longer in the library folder".into()); }
        return Ok(if pictures(&p)?.is_empty() { numbered(book(&p)?) } else { vec![Chap { sid: String::new(), num: Some(1.0), ..Default::default() }] });
    }
    let mut used = std::collections::HashSet::new();
    Ok(names(&p).into_iter().map(|n| {
        let stem = Path::new(&n).file_stem().unwrap_or_default().to_string_lossy().into_owned();
        // Two files with one number (volume 1 chapter 1, volume 2 chapter 1) both stay in the list.
        Chap { num: number(&stem).filter(|x| used.insert(x.to_bits())), name: stem, sid: n, ..Default::default() }
    }).collect())
}

fn zip_of(p: &Path) -> Res<zip::ZipArchive<fs::File>> {
    zip::ZipArchive::new(fs::File::open(p).map_err(|e| e.to_string())?).map_err(|e| format!("{}: {e}", p.display()))
}

/// The pictures of a CBZ, ZIP or folder in page order. An EPUB counts only when it has no text.
fn pictures(p: &Path) -> Res<Vec<String>> {
    let pic = |n: &str| ["jpg", "jpeg", "png", "webp", "gif", "avif"].contains(&ext(Path::new(n)).as_str()) && !n.contains("__MACOSX");
    let mut v: Vec<String> = if p.is_dir() {
        fs::read_dir(p).map_err(|e| e.to_string())?.flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| pic(n)).collect()
    } else if ["cbz", "zip", "epub"].contains(&ext(p).as_str()) {
        let mut z = zip_of(p)?;
        if ext(p) == "epub" && !text::epub(&mut z).is_empty() { return Ok(vec![]); }
        z.file_names().filter(|n| pic(n)).map(str::to_string).collect()
    } else { vec![] };
    v.sort_by_cached_key(|n| natural(n));
    Ok(v)
}

/// The same as addresses for `image`.
pub fn files(p: &Path) -> Res<Vec<String>> { Ok(pictures(p)?.iter().map(|n| format!("file:{}|{n}", p.display())).collect()) }

fn book(p: &Path) -> Res<Vec<text::Section>> {
    if ext(p) == "epub" { return Ok(text::epub(&mut zip_of(p)?)); }
    if fs::metadata(p).is_ok_and(|m| m.len() > 32 << 20) { return Err("This text file is too large to open".into()); }
    let t = String::from_utf8_lossy(&fs::read(p).map_err(|e| e.to_string())?).into_owned();
    Ok(if ext(p) == "txt" { text::txt(&t) } else { text::split(&t) })
}

fn my_pages(sid: &str, ch: &str) -> Res<Pages> {
    let root = books_dir().join(sid);
    let p = if root.is_dir() { root.join(ch) } else { root.clone() };
    let pics = files(&p)?;
    if !pics.is_empty() { return Ok(Pages::Images(pics)); }
    let b = book(&p)?;
    Ok(Pages::Text(if root.is_dir() { b.into_iter().map(|x| x.1).collect() } else { b.into_iter().nth(ch.parse().unwrap_or(0)).map(|x| x.1).ok_or("This chapter is not in the file")? }))
}

// ---- All sources ----

type Installed = Mutex<Option<(Instant, Vec<Value>)>>;
static INSTALLED: Installed = Mutex::new(None);
/// The list of installed extensions changed.
pub fn forget() { *INSTALLED.lock().unwrap() = None; }

/// The installed extensions, asked again after 10 minutes. An error is not kept.
fn installed() -> Vec<Value> {
    if let Some((_, v)) = INSTALLED.lock().unwrap().as_ref().filter(|(t, _)| t.elapsed() < Duration::from_secs(600)) { return v.clone(); }
    let Ok(v) = suwayomi::sources() else { return vec![] };
    *INSTALLED.lock().unwrap() = Some((Instant::now(), v.clone()));
    v
}

pub fn all() -> Vec<Value> {
    let mut v = vec![json!({ "id": "md", "name": "MangaDex", "about": "Manga, manhwa, manhua and webtoons" }), json!({ "id": "pg", "name": "Project Gutenberg", "about": "Classic novels and stories" }),
        json!({ "id": "my", "name": "My files", "about": "CBZ, EPUB and text files on the server" })];
    v.extend(installed());
    v
}

pub fn list(src: &str, what: &str, q: &str, page: u32) -> Res<Vec<Found>> {
    match src {
        "md" => md_list(what, q, page),
        "pg" => pg_list(what, q, page),
        "my" => Ok(if page == 0 { my_list(q) } else { vec![] }),
        _ => suwayomi::list(src, what, q, page),
    }
}

pub fn details(src: &str, sid: &str) -> Res<Option<Found>> {
    match src {
        "md" => md(&format!("/manga/{sid}?{MD_INC}")).map(|v| Some(md_found(&v["data"]))),
        "pg" => pg_details(sid).map(Some),
        "my" => Ok(None),
        _ => suwayomi::details(sid).map(Some),
    }
}

pub fn chapters(src: &str, sid: &str) -> Res<Vec<Chap>> {
    match src {
        "md" => md_chapters(sid),
        "pg" => pg_book(sid).map(numbered),
        "my" => my_chapters(sid),
        "none" => Ok(vec![]),
        _ => suwayomi::chapters(sid),
    }
}

pub fn pages(src: &str, sid: &str, ch: &str) -> Res<Pages> {
    match src {
        "md" => md_pages(ch).map(Pages::Images),
        "pg" => pg_book(sid)?.into_iter().nth(ch.parse().unwrap_or(0)).map(|x| Pages::Text(x.1)).ok_or("This chapter is not in the book".into()),
        "my" => my_pages(sid, ch),
        _ => suwayomi::pages(ch).map(Pages::Images),
    }
}

/// One picture. `at` always comes from a source or the database, never from the browser.
pub fn image(at: &str) -> Res<(Vec<u8>, &'static str)> {
    use std::io::Read;
    const MAX: u64 = 40 << 20;
    let t = Instant::now();
    let b = if let Some((p, n)) = at.strip_prefix("file:").and_then(|f| f.split_once('|')) {
        let p = Path::new(p);
        if p.is_dir() { fs::read(p.join(n)).map_err(|e| e.to_string())? } else {
            let mut b = vec![];
            zip_of(p)?.by_name(n).map_err(|e| e.to_string())?.take(MAX).read_to_end(&mut b).map_err(|e| e.to_string())?;
            b
        }
    } else { bytes(at, MAX).inspect_err(|_| if at.contains("mangadex.network/") { md_report(at, false, 0, t) })? };
    if at.contains("mangadex.network/") { md_report(at, true, b.len(), t); }
    // The type comes from the data itself, so nothing that is not a picture reaches the page.
    let kind = match &b[..] {
        [0xFF, 0xD8, ..] => "image/jpeg",
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [b'G', b'I', b'F', ..] => "image/gif",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "image/webp",
        [_, _, _, _, b'f', b't', b'y', b'p', b'a', b'v', b'i', ..] => "image/avif",
        _ => return Err("The source did not send a picture".into()),
    };
    Ok((b, kind))
}

/// A full shelf asks for many covers at once, and some connections drop: those are asked again.
pub fn steady(at: &str) -> Res<(Vec<u8>, &'static str)> {
    let mut r = image(at);
    for n in 1..4 {
        if !r.as_ref().is_err_and(|e| e.contains(": io: ")) { break; }
        std::thread::sleep(Duration::from_millis(200 * n));
        r = image(at);
    }
    r
}

/// The cover of a title of our own: its first page.
pub fn cover(src: &str, sid: &str, cover: &str) -> Res<(Vec<u8>, &'static str)> {
    if src != "my" { return steady(cover); }
    let ch = my_chapters(sid)?.into_iter().next().map(|c| c.sid).unwrap_or_default();
    match my_pages(sid, &ch)? { Pages::Images(p) => image(&p[0]), _ => Err("No cover".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_that_asks_for_a_break_gets_one() {
        // Answers one request with this status and Retry-After, then one with 200.
        let site = |code: u16, after: Option<&'static str>| {
            let s = tiny_http::Server::http("127.0.0.1:0").unwrap();
            let url = format!("http://{}/a", s.server_addr());
            std::thread::spawn(move || for (code, after) in [(code, after), (200, None)] {
                let mut r = tiny_http::Response::from_string("ok").with_status_code(code);
                if let Some(a) = after { r.add_header(tiny_http::Header::from_bytes("Retry-After", a).unwrap()); }
                s.recv().unwrap().respond(r).unwrap();
            });
            url
        };
        let ask = |u: &str| { let t = Instant::now(); (fetch(u, 99), t.elapsed()) };
        let short = site(429, Some("1"));
        assert_eq!(break_of(&ask(&short).0.unwrap_err()), Some(Duration::from_secs(1)));
        let (r, t) = ask(&short);
        assert!(r.unwrap() == b"ok" && t > Duration::from_millis(900), "{t:?}");
        for long in [site(429, None), site(503, Some("60"))] {
            assert!(ask(&long).0.is_err());
            let (r, t) = ask(&long);
            assert!(r.unwrap_err().contains("break") && t < Duration::from_millis(500), "{t:?}");
        }
        let gone = site(404, None);
        assert_eq!(ask(&gone).0.unwrap_err(), "source did not answer: http status: 404");
        assert_eq!(ask(&gone).0.unwrap(), b"ok"); // other errors ask for no break
    }

    #[test]
    fn chapter_numbers_and_order() {
        for (n, want) in [("Tin Kettle v02 c013", Some(13.0)), ("Chapter 10.5 - The End 2", Some(10.5)), ("Nova #7 (2012)", Some(7.0)), ("012", Some(12.0)), ("Magic 3", Some(3.0)), ("Extra", None)] {
            assert_eq!(number(n), want, "{n}");
        }
        assert!(natural("Chapter 2") < natural("Chapter 10"));
        assert_eq!(Chap { num: Some(12.0), ..Default::default() }.key(), "12");
        assert_eq!(Chap { num: Some(10.5), ..Default::default() }.key(), "10.5");
    }
}
