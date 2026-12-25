// A cover for a title whose source gives none: the same work in the library or in an open catalogue, or else one that we draw.
use crate::{db, lib, sources::{self, plain, Found, Res, WEB}, text::esc};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{collections::HashSet, sync::{mpsc::{channel, Sender}, LazyLock, Mutex}, thread, time::Duration};

const AGAIN: i64 = 30 * 86400; // seconds before a title that no catalogue has is looked up again

/// The address that an earlier look found, or an empty one when it found nothing. None: look (again).
/// It counts only as long as the source gives the same cover address as then.
pub fn known(c: &Connection, id: i64, cover: &str) -> rusqlite::Result<Option<String>> {
    c.query_row("SELECT url FROM art WHERE title=? AND cover=? AND (url<>'' OR at>?)", params![id, cover, db::now() - AGAIN], |r| r.get(0)).optional()
}

/// The source has no picture here. Other errors can be over in a moment, so they start no look.
pub fn gone(e: &str) -> bool { e.is_empty() || e.contains("http status: 4") || e.contains("did not send a picture") }

static WANTED: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(Default::default);
pub fn waiting(id: i64) -> bool { WANTED.lock().unwrap().contains(&id) }

/// Looks for a cover behind the page, one title after the other, so that no page waits for a catalogue.
pub fn find(id: i64) {
    static QUEUE: LazyLock<Sender<i64>> = LazyLock::new(|| {
        let (tx, rx) = channel();
        thread::spawn(move || for id in rx {
            let r = look(id);
            WANTED.lock().unwrap().remove(&id);
            // Nothing is stored after an error, so the title comes back when its cover is asked for again.
            if let Err(e) = r { eprintln!("cover {id}: {e}"); thread::sleep(Duration::from_secs(60)); }
        });
        tx
    });
    if WANTED.lock().unwrap().insert(id) { let _ = QUEUE.send(id); }
}

fn look(id: i64) -> Res<()> {
    let Some(t) = db::title(&lib(), id).map_err(|e| e.to_string())? else { return Ok(()) };
    let s = |k: &str| t[k].as_str().unwrap_or("");
    let (src, cover) = (s("source"), s("cover"));
    // An imported title keeps its other names in the description.
    let more = match src {
        "none" => Found { alts: s("descr").lines().map(str::to_string).collect(), ..Default::default() },
        _ => sources::details(src, s("sid")).unwrap_or_else(|e| { eprintln!("details {src} {}: {e}", s("sid")); None }).unwrap_or_default(),
    };
    let f = Found { name: s("name").into(), author: if s("author").is_empty() { more.author } else { s("author").into() }, alts: more.alts, ..Default::default() };
    let url = other(&f, src)?;
    println!("cover of {}: {}", f.name, if url.is_empty() { "no safe match" } else { &url });
    lib().execute("INSERT OR REPLACE INTO art(title, cover, url, at) VALUES(?,?,?,?)", params![id, cover, url, db::now()]).map_err(|e| e.to_string())?;
    Ok(())
}

/// Only a picture that loads counts. A dropped connection says nothing about the picture, so that is an error and no miss.
fn picture(f: Option<&Found>) -> Res<Option<String>> { f.map(|f| &f.cover).filter(|u| !u.is_empty()).map_or(Ok(None), |u| seen(u, sources::steady(u))) }
fn seen<T>(u: &str, r: Res<T>) -> Res<Option<String>> { match r { Ok(_) => Ok(Some(u.into())), Err(e) if gone(&e) => Ok(None), Err(e) => Err(e) } }

fn other(f: &Found, src: &str) -> Res<String> {
    let ours: Vec<Found> = lib().prepare("SELECT name, author, cover, source FROM title WHERE cover<>'' AND source NOT IN ('pg','my','none',?)")
        .and_then(|mut q| q.query_map([src], |r| Ok(Found { name: r.get(0)?, author: r.get(1)?, cover: r.get(2)?, ..Default::default() }))?.collect())
        .map_err(|e| e.to_string())?;
    if let Some(u) = picture(same(f, &ours))? { return Ok(u); }
    // The catalogues know the Latin names best.
    let mut names = vec![&f.name];
    names.extend(f.alts.iter().filter(|n| n.is_ascii() && plain(n) != plain(&f.name)).take(2));
    for ask in [sources::md_works as fn(&str) -> Res<Vec<Found>>, |n| anilist(json!({ "q": n }))] {
        for n in &names { if let Some(u) = picture(same(f, &ask(n)?))? { return Ok(u); } }
    }
    Ok(String::new())
}

/// AniList by name.
fn anilist(by: Value) -> Res<Vec<Found>> {
    const ASK: &str = "query($q:String){Page(perPage:20){media(search:$q,type:MANGA,format_not:NOVEL){title{romaji english native}synonyms coverImage{extraLarge}staff(perPage:6){nodes{name{full}}}}}}";
    let r = WEB.post("https://graphql.anilist.co").header("Content-Type", "application/json").send(&json!({ "query": ASK, "variables": by }).to_string());
    thread::sleep(Duration::from_secs(2)); // it allows 30 questions a minute
    let text = r.map_err(|e| format!("source did not answer: {e}"))?.body_mut().read_to_string().map_err(|e| format!("source stopped answering: {e}"))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let all = |v: &Value| v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>();
    Ok(v["data"]["Page"]["media"].as_array().into_iter().flatten().map(|m| Found {
        name: m["title"]["romaji"].as_str().unwrap_or("").into(),
        alts: all(&m["synonyms"]).into_iter().chain(["english", "native"].iter().filter_map(|k| m["title"][k].as_str()).map(str::to_string)).collect(),
        author: m["staff"]["nodes"].as_array().into_iter().flatten().filter_map(|s| s["name"]["full"].as_str()).collect::<Vec<_>>().join(", "),
        cover: m["coverImage"]["extraLarge"].as_str().filter(|u| !u.contains("/default")).unwrap_or("").into(), ..Default::default()
    }).collect())
}

/// Do two author fields name the same person? One name in common is enough, because sites write the others in many ways:
/// "EXAMPLE Taro", "Tarou Example". A very short name (Lee, Kim) says nothing.
fn shared(a: &str, b: &str) -> bool {
    let words = |s: &str| s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| w.len() > 3 && !["unknown", "updating", "studio"].contains(w)).map(str::to_string).collect::<HashSet<_>>();
    !words(a).is_disjoint(&words(b))
}

/// The same work in a list, or nothing: a wrong cover is worse than a drawn one. A name must be equal, not only alike.
/// With one hit, a long name is enough. A short name, or several hits, need the same author too.
fn same<'a>(f: &Found, list: &'a [Found]) -> Option<&'a Found> {
    let long = |n: &str| n.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum::<usize>() > 11;
    // Some sites give all other names in one text.
    let alts = f.alts.iter().flat_map(|a| a.split([',', ';', '•']).chain([&a[..]])).map(plain).filter(|n| long(n)).collect();
    for want in [HashSet::from([plain(&f.name)]), alts] {
        let hits: Vec<_> = list.iter().filter_map(|h| h.alts.iter().chain([&h.name]).map(|n| plain(n)).find(|n| !n.is_empty() && want.contains(n)).map(|n| (h, n))).collect();
        let by: Vec<_> = hits.iter().filter(|(h, _)| shared(&f.author, &h.author)).collect();
        // A site can name the authors of two works with one name together, which fits both.
        if let Some((h, _)) = by.first() { return by.iter().all(|x| shared(&h.author, &x.0.author)).then_some(*h); }
        match &hits[..] { [] => {} [(h, n)] if long(n) => return Some(h), _ => return None }
    }
    None
}

/// The width of a letter as a part of its height, a little too wide so that no line leaves the cover.
fn wide(c: char) -> f32 {
    match c { '\u{1100}'..='\u{1dff}' | '\u{2e80}'.. => 1.0, 'm' | 'w' | 'M' | 'W' => 0.95, ' ' | 'i' | 'j' | 'l' | 't' | 'f' | 'r' | 'I' | '.' | ',' | '\'' | '!' | ':' | '-' => 0.42, c if c.is_uppercase() => 0.8, _ => 0.6 }
}

/// Lines of at most this width, and whether a word was too long for one line.
fn wrap(s: &str, max: f32) -> (Vec<String>, bool) {
    let (mut lines, mut cut) = (vec![String::new()], false);
    let len = |s: &str| s.chars().map(wide).sum::<f32>();
    for w in s.split_whitespace() {
        let last = lines.last_mut().unwrap();
        if last.is_empty() { } else if len(last) + 0.42 + len(w) <= max { last.push(' '); } else { lines.push(String::new()); }
        for c in w.chars() {
            let last = lines.last_mut().unwrap();
            if len(last) + wide(c) <= max { last.push(c); continue; }
            cut |= wide(c) < 1.0; // Chinese, Japanese and Korean may go to the next line anywhere
            lines.push(c.into());
        }
    }
    (lines, cut)
}

/// A dark book with the title and the author on it, in a colour that comes from the title.
pub fn draw(name: &str, author: &str) -> Vec<u8> {
    let safe = |s: &str| s.chars().filter(|c| c.is_whitespace() || !c.is_control() && !matches!(c, '\u{fffe}' | '\u{ffff}')).collect::<String>();
    let (name, author) = (safe(name), safe(author));
    let hue = plain(&name).bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b.into())) % 360;
    // The largest letters that hold the whole title. Only an endless one is cut.
    let fit = |size: f32| { let (l, cut) = wrap(&name, 158.0 / size); (l.len() as f32 * size * 1.25 <= 196.0 && !cut).then_some((size, l)) };
    let (size, lines) = [28.0, 24.0, 20.0, 17.0, 14.0, 12.0].into_iter().find_map(fit).unwrap_or_else(|| {
        let mut l = wrap(&name, 156.0 / 12.0).0;
        if l.len() > 13 { l.truncate(13); l[12].pop(); l[12].push('…'); }
        (12.0, l)
    });
    let rows = |l: &[String], x: f32, y: f32, step: f32| l.iter().enumerate().map(|(i, t)| format!("<tspan x=\"{x}\" y=\"{:.1}\">{}</tspan>", y + i as f32 * step, esc(t))).collect::<String>();
    let mut by = wrap(if ["unknown", "updating"].contains(&author.trim().to_lowercase().as_str()) { "" } else { &author }, 158.0 / 11.0).0;
    if by.len() > 2 { by.truncate(2); by[1].pop(); by[1].push('…'); }
    format!("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 200 300\" width=\"400\" height=\"600\"><defs><linearGradient id=\"g\" x2=\".6\" y2=\"1\"><stop stop-color=\"hsl({hue},38%,25%)\"/><stop offset=\"1\" stop-color=\"hsl({hue},42%,11%)\"/></linearGradient></defs>\
        <rect width=\"200\" height=\"300\" fill=\"url(#g)\"/><path d=\"M10 0V300\" stroke=\"#0005\" stroke-width=\"2\"/><path d=\"M22 32H60M22 252H178\" stroke=\"hsl({hue},50%,62%)\" stroke-width=\"2\"/>\
        <g font-family=\"Georgia,'Palatino Linotype',serif\"><text font-size=\"{size}\" font-weight=\"600\" fill=\"#f3eee6\">{}</text><text font-size=\"11\" fill=\"#cfc6bb\">{}</text></g></svg>",
        rows(&lines, 22.0, 42.0 + size, size * 1.25), rows(&by, 22.0, 270.0, 14.0)).into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work(name: &str, alts: &[&str], author: &str) -> Found { Found { name: name.into(), alts: alts.iter().map(|a| a.to_string()).collect(), author: author.into(), ..Default::default() } }

    #[test]
    fn only_the_same_work_gives_its_cover() {
        let hit = |f: &Found, l: &[Found]| same(f, l).map(|h| h.author.clone());
        let f = work("Paper Lanterns Drift North", &["Every Harbour Sleeps Alone, 종이 등불은 북쪽으로", "Lanterns"], "");
        // Alike is not equal, also when it is the only answer. A short other name proves nothing.
        assert_eq!(hit(&f, &[work("Paper Lanterns Drift North Again", &["Lanterns", "The Paper Lanterns Drift North"], "x")]), None);
        assert_eq!(hit(&f, &[work("Other", &[], "x"), work("paper lanterns drift north!", &[], "a")]).unwrap(), "a");
        assert_eq!(hit(&f, &[work("Other", &["종이 등불은 북쪽으로"], "a")]).unwrap(), "a");
        // Two works with one name: the author decides, and without an author nothing does.
        let two = [work("Old Pier", &[], "Someone Else"), work("OldPier", &[], "Tarou Example, Ivor")];
        assert_eq!(hit(&work("Old Pier", &[], "EXAMPLE Taro"), &two).unwrap(), "Tarou Example, Ivor");
        for by in ["", "Unknown", "Lee Ken", "Taro Example, Someone"] { assert_eq!(hit(&work("Old Pier", &[], by), &two), None, "{by}"); }
        assert!(hit(&work("Old Pier", &[], "Ivor"), &[two[1].clone(), work("Old Pier", &[], "Ivor")]).is_some()); // one work, two entries
        assert_eq!(hit(&work("Old Pier", &[], ""), &two[..1]), None); // one hit, but a short name
        assert_eq!(hit(&work("!!", &[], ""), &[work("??", &[], "")]), None);
        assert!(!shared("Unknown", "Unknown") && !shared("", "") && !shared("LEE Jin", "Lee Han") && shared("Han-Na (한나); Bora (보라)", "보라"));
    }

    #[test]
    fn a_drawn_cover_is_safe_and_holds_the_title() {
        let svg = |n: &str, a: &str| String::from_utf8(draw(n, a)).unwrap();
        let s = svg("</text><script>alert(1)</script> & \u{0}\u{1b}\"x\"", "<b>A & B</b>");
        assert!(!s.contains("<script") && !s.contains("<b>") && !s.contains(['\u{0}', '\u{1b}']) && s.contains("&amp;") && s.contains("&lt;"), "{s}");
        assert_eq!(s.matches('&').count(), s.matches("&amp;").count() + s.matches("&lt;").count() + s.matches("&gt;").count());
        // Long titles get small letters, and only an endless one is cut.
        let size = |s: &str| crate::sources::between(s, "<text font-size=\"", "\"").unwrap().parse::<u32>().unwrap();
        let long = svg("I Moved Into A Lighthouse For Some Quiet, But The Village Moved In With Me Since It Was So Cosy ~My Noisy Boss~", "Penname");
        assert!(size(&svg("Nova", "")) == 28 && size(&long) < 28 && !long.contains('…') && long.contains("Boss~"), "{long}");
        for n in ["x".repeat(3000), "漢".repeat(3000)] { let s = svg(&n, &n); assert!(s.contains('…') && s.len() < 4000); }
        assert!(svg("", "").ends_with("</svg>"));
        assert_ne!(svg("A", "").split("hsl(").nth(1).unwrap()[..3], svg("B", "").split("hsl(").nth(1).unwrap()[..3]);
        assert!(!svg("A", "Unknown").contains("Unknown"));
    }

    #[test]
    fn a_dropped_connection_is_no_miss() {
        assert_eq!(seen("u", Ok(())), Ok(Some("u".into())));
        for gone in ["source did not answer: http status: 404", "The source did not send a picture"] { assert_eq!(seen::<()>("u", Err(gone.into())), Ok(None)); }
        for e in ["source did not answer: io: Peer disconnected", "source did not answer: http status: 502", "source asks for a break of 30 seconds"] { assert!(seen::<()>("u", Err(e.into())).is_err(), "{e}"); }
    }

    #[test]
    fn a_look_is_kept_until_the_source_has_another_cover() {
        let c = db::open(":memory:").unwrap();
        let id = db::upsert(&c, "sw:2", &Found { sid: "a".into(), name: "A".into(), ..Default::default() }).unwrap();
        let put = |url: &str, at: i64| c.execute("INSERT OR REPLACE INTO art(title, cover, url, at) VALUES(?,'old',?,?)", params![id, url, at]).unwrap();
        assert_eq!(known(&c, id, "old").unwrap(), None);
        put("https://x.org/a.jpg", 0);
        assert_eq!(known(&c, id, "old").unwrap().unwrap(), "https://x.org/a.jpg");
        assert_eq!(known(&c, id, "new").unwrap(), None);
        put("", db::now());
        assert_eq!(known(&c, id, "old").unwrap().unwrap(), "");
        put("", db::now() - AGAIN - 1);
        assert_eq!(known(&c, id, "old").unwrap(), None);
        c.execute("DELETE FROM title WHERE id=?", [id]).unwrap(); // the look goes with its title
    }
}
