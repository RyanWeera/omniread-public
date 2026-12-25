// Reads a Paperback 0.8 backup (.pas4: a zip of JSON tables) or a typed list. The format is not documented: field
// names come from the open-source backup converters, so every field may be missing.
use crate::{db::{now, Import}, sources::plain};
use serde_json::{Map, Value};
use std::{collections::HashMap, io::{Cursor, Read}};

const UNPACKED: u64 = 128 << 20; // all tables together: a zip can hold far more than its size
const TITLES: usize = 5000;
const APPLE: f64 = 978_307_200.0; // Paperback counts seconds from 2001

type Marks = HashMap<u64, (f64, bool, i64, i64)>; // chapter number -> number, done, page, pages

pub fn read(raw: &[u8]) -> Result<Vec<Import>, String> {
    if raw.starts_with(b"PK") { return backup(raw); }
    let s = std::str::from_utf8(raw).map_err(|_| "This is not a Paperback backup")?;
    if s.contains("[AppDelegate:") || s.contains("[ExtensionManager:") {
        return Err("This is Paperback's log, which does not hold your library. In Paperback open Settings, Backups, New Backup, and choose that file".into());
    }
    if s.lines().count() > TITLES { return Err(format!("Add at most {TITLES} titles at one time")); }
    if s.trim_start().starts_with('{') { return Err("This backup is from an old Paperback version. Make a new one with Paperback 0.8".into()); }
    list(s)
}

/// "#shelf", then "Title | last chapter read" on each line.
fn list(s: &str) -> Result<Vec<Import>, String> {
    let mut shelf = "reading";
    let mut out = vec![];
    for l in s.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match l { "#watchlist" => { shelf = "watchlist"; continue } "#completed" => { shelf = "completed"; continue } "#reading" => { shelf = "reading"; continue } _ => {} }
        let (name, upto) = match l.rsplit_once('|') {
            Some((n, c)) => (n.trim(), Some(c.trim().parse::<f64>().ok().filter(|c| c.is_finite()).ok_or(format!("\"{}\" is not a chapter number ({n})", c.trim()))?)),
            None => (l, None),
        };
        let upto = upto.or((shelf == "completed").then_some(crate::db::ALL));
        out.push(Import { name: name.chars().take(300).collect(), alts: vec![], md: String::new(), author: String::new(), shelf, read: vec![], upto, touched: now() });
    }
    Ok(out)
}

fn table(z: &mut zip::ZipArchive<Cursor<&[u8]>>, left: &mut u64, want: &str) -> Result<Map<String, Value>, String> {
    let mut all = Map::new();
    let names: Vec<String> = z.file_names().filter(|n| plain(n.rsplit('/').next().unwrap_or(n)).starts_with(want)).map(str::to_string).collect();
    for n in names {
        let mut b = vec![];
        z.by_name(&n).map_err(|e| e.to_string())?.take(*left + 1).read_to_end(&mut b).map_err(|e| e.to_string())?;
        *left = left.checked_sub(b.len() as u64).ok_or("This backup is too large")?;
        match serde_json::from_slice(&b).map_err(|e| format!("{n} in the backup is damaged: {e}"))? {
            Value::Object(o) => all.extend(o),
            Value::Array(l) => all.extend(l.into_iter().filter_map(|v| Some((v["id"].as_str()?.to_string(), v)))),
            _ => {}
        }
    }
    Ok(all)
}

fn backup(raw: &[u8]) -> Result<Vec<Import>, String> {
    let mut z = zip::ZipArchive::new(Cursor::new(raw)).map_err(|e| format!("The backup file is damaged: {e}"))?;
    let left = &mut { UNPACKED };
    let lib = table(&mut z, left, "librarymanga")?;
    if lib.is_empty() {
        let has: Vec<&str> = z.file_names().take(12).collect();
        return Err(format!("There is no Paperback library in this file. It holds: {}", has.join(", ")));
    }
    let (infos, srcs) = (table(&mut z, left, "mangainfo")?, table(&mut z, left, "sourcemanga")?);
    let (chaps, marks) = (table(&mut z, left, "chapterv")?, table(&mut z, left, "chapterprogressmarker")?);
    let tabs = table(&mut z, left, "librarytab")?;

    // source manga id -> what was read there
    let mut read: HashMap<&str, Marks> = HashMap::new();
    for m in marks.values() {
        let Some(c) = m["chapter"]["id"].as_str().and_then(|id| chaps.get(id)) else { continue };
        let (Some(num), Some(src)) = (c["chapNum"].as_f64().or_else(|| c["chapNum"].as_str()?.parse().ok()), c["sourceManga"]["id"].as_str()) else { continue };
        let (page, pages) = (m["lastPage"].as_i64().unwrap_or(0).max(0), m["totalPages"].as_i64().unwrap_or(0).max(0));
        let done = m["completed"] == true;
        if !done && page == 0 { continue; }
        // Two groups can have the same chapter. Read once is read.
        let e = read.entry(src).or_default().entry(num.to_bits()).or_insert((num, done, page, pages));
        e.1 |= done;
    }
    let mut out = vec![];
    for (key, l) in &lib {
        let first = l["primarySource"]["id"].as_str();
        let info = first.and_then(|s| srcs.get(s)).and_then(|s| s["mangaInfo"]["id"].as_str()).and_then(|i| infos.get(i))
            .or_else(|| infos.get(l["id"].as_str().unwrap_or(key)));
        let Some(info) = info else { continue };
        let Some(name) = info["titles"][0].as_str().filter(|n| !n.is_empty()) else { continue };
        let mut ids: Vec<&str> = first.into_iter().chain(l["secondarySources"].as_array().into_iter().flatten().filter_map(|s| s["id"].as_str())).collect();
        let md = ids.iter().filter_map(|i| srcs.get(*i)).filter(|s| s["sourceId"] == "MangaDex").filter_map(|s| s["mangaId"].as_str())
            .find(|m| m.len() == 36 && m.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')).unwrap_or("").to_string();
        // The same title read at a source that is not in the library any more counts too.
        ids.extend(read.keys().filter(|s| srcs.get(**s).and_then(|s| infos.get(s["mangaInfo"]["id"].as_str()?)?["titles"][0].as_str()).is_some_and(|n| plain(n) == plain(name))));
        let alts = info["titles"].as_array().into_iter().flatten().skip(1).filter_map(|n| n.as_str())
            .map(|n| n.trim_start_matches("Alternative :").trim().to_string()).filter(|n| !plain(n).is_empty() && n != name).take(30).collect();
        let mut got: HashMap<u64, (f64, bool, i64, i64)> = HashMap::new();
        for (k, v) in ids.iter().filter_map(|i| read.get(*i)).flatten() { got.entry(*k).and_modify(|e| e.1 |= v.1).or_insert(*v); }
        let tab = l["libraryTabs"].as_array().into_iter().flatten()
            // A title names its tabs by id; the names are in a table of their own.
            .filter_map(|t| t["name"].as_str().or_else(|| { let id = t["id"].as_str().or(t.as_str())?; tabs.get(id).map_or(Some(id), |t| t["name"].as_str()) }))
            .collect::<Vec<_>>().join(" ").to_lowercase();
        let is = |w: &[&str]| w.iter().any(|w| tab.contains(w));
        let shelf = if is(&["complete", "finish", "done"]) { "completed" } else if is(&["plan", "watch", "want", "later", "to read"]) { "watchlist" }
            else if is(&["reading"]) || !got.is_empty() { "reading" } else { "watchlist" };
        let when = ["lastRead", "dateBookmarked"].iter().filter_map(|k| l[k].as_f64()).find(|t| *t > 0.0).map_or(now(), |t| (if t < 1e9 { t + APPLE } else { t }) as i64);
        // Completed means read up to the last chapter read, so a newer chapter moves it back to Reading.
        let upto = (shelf == "completed").then(|| got.values().filter(|r| r.1).map(|r| r.0).reduce(f64::max).unwrap_or(crate::db::ALL));
        out.push(Import { name: name.into(), alts, md, author: info["author"].as_str().unwrap_or("").into(), shelf, read: got.into_values().collect(), upto, touched: when.min(now()) });
    }
    out.sort_by_key(|i| i.md.is_empty()); // of two titles with one name, the one with a known source stays
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn paperback_backup() {
        let mut w = zip::ZipWriter::new(Cursor::new(vec![]));
        for (n, s) in [
            ("__LIBRARY_MANGA_V4", r#"{"l1":{"id":"i1","primarySource":{"id":"s1"},"libraryTabs":[],"lastRead":600000000.0},"l2":{"id":"i2","primarySource":{"id":"s2"},"libraryTabs":[{"name":"Finished"}]},"l3":{"id":"i3","primarySource":{"id":"s3"}},"l4":{"id":"i4","primarySource":{"id":"s4"},"libraryTabs":["T1"]}}"#),
            ("__MANGA_INFO_V4", r#"{"i9":{"titles":["Lily!"]},"i1":{"titles":["Lily","Alternative : Yuri","/"],"rating":"5"},"i2":{"titles":["Done One"]},"i3":{"titles":["New One"]},"i4":{"titles":["By Tab Id"]}}"#),
            ("__LIBRARY_TAB_V4", r#"{"T1":{"id":"T1","name":"Completed","sortOrder":1}}"#),
            ("__SOURCE_MANGA_V4", r#"{"s1":{"sourceId":"MangaDex","mangaId":"00000000-0000-4000-8000-000000000001","mangaInfo":{"id":"i1"}},"s9":{"mangaInfo":{"id":"i9"}},"s2":{"mangaInfo":{"id":"i2"}},"s3":{"mangaInfo":{"id":"i3"}}}"#),
            ("__CHAPTER_V4", r#"{"c1":{"chapNum":1,"sourceManga":{"id":"s1"}},"c2":{"chapNum":"2.5","sourceManga":{"id":"s1"}},"c2b":{"chapNum":2.5,"sourceManga":{"id":"s1"}},"c3":{"chapNum":3,"sourceManga":{"id":"s9"}}}"#),
            ("__CHAPTER_PROGRESS_MARKER_V4-1", r#"{"a":{"chapter":{"id":"c1"},"completed":true},"b":{"chapter":{"id":"c2"},"completed":false,"lastPage":4,"totalPages":9}}"#),
            ("__CHAPTER_PROGRESS_MARKER_V4-2", r#"{"c":{"chapter":{"id":"c2b"},"completed":false,"lastPage":0},"d":{"chapter":{"id":"c3"},"completed":true}}"#),
        ] { w.start_file(n, zip::write::SimpleFileOptions::default()).unwrap(); w.write_all(s.as_bytes()).unwrap(); }
        let l = read(&w.finish().unwrap().into_inner()).unwrap();
        let get = |n: &str| l.iter().find(|i| i.name == n).unwrap();
        assert_eq!(get("By Tab Id").shelf, "completed");
        let mut r = get("Lily").read.clone();
        r.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(r, [(1.0, true, 0, 0), (2.5, false, 4, 9), (3.0, true, 0, 0)]);
        assert_eq!((get("Lily").md.len(), &get("Lily").alts[..], get("Done One").upto), (36, &["Yuri".to_string()][..], Some(crate::db::ALL)));
        assert_eq!((get("Lily").shelf, get("Lily").touched), ("reading", 1_578_307_200));
        assert_eq!((get("Done One").shelf, get("New One").shelf), ("completed", "watchlist"));
    }

    #[test]
    fn typed_list_and_wrong_files() {
        let l = read(b"#watchlist\nA\n\nB | 10.5\n").unwrap();
        assert_eq!((l[0].shelf, l[0].upto, l[1].name.as_str(), l[1].upto), ("watchlist", None, "B", Some(10.5)));
        let l = read(b"#watchlist\nAlpha\n#reading\nBeta\n").unwrap();
        assert_eq!((l[0].shelf, l[1].shelf), ("watchlist", "reading"));
        assert!(read(b"#reading\nA | ten").is_err());
        assert!(read(b"[INFO] [x] [AppDelegate:y] z").err().unwrap().contains("log"));
    }
}
