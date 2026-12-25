// Library, chapters and progress. The shelf rule is in settle().
use crate::sources::{Chap, Found};
use rusqlite::{params, Connection, OptionalExtension, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

pub const ALL: f64 = 1e9; // "upto" for a title that was finished before its chapter list was known

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_secs() as i64
}

pub fn open(path: &str) -> Result<Connection> {
    let c = Connection::open(path)?;
    c.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;
        CREATE TABLE IF NOT EXISTS title(id INTEGER PRIMARY KEY, source TEXT NOT NULL, sid TEXT NOT NULL, name TEXT NOT NULL,
          cover TEXT NOT NULL DEFAULT '', descr TEXT NOT NULL DEFAULT '', author TEXT NOT NULL DEFAULT '',
          status TEXT NOT NULL DEFAULT '', kind TEXT NOT NULL DEFAULT '', checked INTEGER NOT NULL DEFAULT 0,
          seen INTEGER NOT NULL DEFAULT 0, UNIQUE(source, sid));
        CREATE TABLE IF NOT EXISTS chapter(title INTEGER NOT NULL REFERENCES title(id) ON DELETE CASCADE, key TEXT NOT NULL,
          sid TEXT NOT NULL, num REAL, name TEXT NOT NULL, grp TEXT NOT NULL, at TEXT NOT NULL, ord INTEGER NOT NULL,
          PRIMARY KEY(title, key));
        CREATE TABLE IF NOT EXISTS entry(title INTEGER PRIMARY KEY REFERENCES title(id), shelf TEXT NOT NULL,
          touched INTEGER NOT NULL, fresh INTEGER NOT NULL DEFAULT 0, upto REAL);
        CREATE TABLE IF NOT EXISTS progress(title INTEGER NOT NULL REFERENCES title(id), key TEXT NOT NULL,
          page INTEGER NOT NULL, pages INTEGER NOT NULL, done INTEGER NOT NULL, at INTEGER NOT NULL, PRIMARY KEY(title, key));
        CREATE TABLE IF NOT EXISTS saved(id INTEGER PRIMARY KEY AUTOINCREMENT, title INTEGER NOT NULL REFERENCES title(id), key TEXT NOT NULL,
          state TEXT NOT NULL, error TEXT NOT NULL DEFAULT '', file TEXT NOT NULL DEFAULT '', bytes INTEGER NOT NULL DEFAULT 0, UNIQUE(title, key));
        CREATE TABLE IF NOT EXISTS art(title INTEGER PRIMARY KEY REFERENCES title(id) ON DELETE CASCADE, cover TEXT NOT NULL,
          url TEXT NOT NULL, at INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS chapter_ord ON chapter(title, ord);
        CREATE INDEX IF NOT EXISTS title_checked ON title(checked);
        CREATE INDEX IF NOT EXISTS title_seen ON title(seen);
        CREATE INDEX IF NOT EXISTS entry_touched ON entry(touched);",
    )?;
    Ok(c)
}

pub fn upsert(c: &Connection, source: &str, f: &Found) -> Result<i64> {
    // An empty field never replaces a known one: search results carry less than a details page.
    c.query_row(
        "INSERT INTO title(source, sid, name, cover, descr, author, status, kind, seen) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)
         ON CONFLICT(source, sid) DO UPDATE SET name=excluded.name, seen=excluded.seen,
           cover=iif(excluded.cover='',cover,excluded.cover), descr=iif(excluded.descr='',descr,excluded.descr),
           author=iif(excluded.author='',author,excluded.author), status=iif(excluded.status='',status,excluded.status),
           kind=iif(excluded.kind='',kind,excluded.kind) RETURNING id",
        params![source, f.sid, f.name, f.cover, f.descr, f.author, f.status, f.kind, now()],
        |r| r.get(0),
    )
}

pub fn title(c: &Connection, id: i64) -> Result<Option<Value>> {
    c.query_row("SELECT id,source,sid,name,cover,descr,author,status,kind,checked FROM title WHERE id=?", [id], |r| {
        Ok(json!({ "id": r.get::<_, i64>(0)?, "source": r.get::<_, String>(1)?, "sid": r.get::<_, String>(2)?, "name": r.get::<_, String>(3)?,
            "cover": r.get::<_, String>(4)?, "descr": r.get::<_, String>(5)?, "author": r.get::<_, String>(6)?,
            "status": r.get::<_, String>(7)?, "kind": r.get::<_, String>(8)?, "checked": r.get::<_, i64>(9)? }))
    }).optional()
}

/// Replaces the chapter list, then moves the title to the right shelf.
pub fn set_chapters(c: &mut Connection, id: i64, list: &[Chap]) -> Result<()> {
    let t = c.transaction()?;
    t.execute("UPDATE title SET checked=? WHERE id=?", params![now(), id])?;
    // An empty answer for a title that had chapters is a source problem, not news.
    if !list.is_empty() {
        // A saved chapter stays in the list when the source drops it.
        let kept: Vec<Chap> = t.prepare("SELECT c.sid, c.num, c.name, c.grp, c.at FROM chapter c JOIN saved s ON s.title=c.title AND s.key=c.key WHERE c.title=? AND s.state='done' ORDER BY c.ord")?
            .query_map([id], |r| Ok(Chap { sid: r.get(0)?, num: r.get(1)?, name: r.get(2)?, grp: r.get(3)?, at: r.get(4)? }))?.collect::<Result<_>>()?;
        t.execute("DELETE FROM chapter WHERE title=?", [id])?;
        let mut q = t.prepare("INSERT OR IGNORE INTO chapter(title,key,sid,num,name,grp,at,ord) VALUES(?,?,?,?,?,?,?,?)")?;
        for (i, ch) in list.iter().enumerate() {
            q.execute(params![id, ch.key(), ch.sid, ch.num, ch.name, ch.grp, ch.at, i as i64])?;
        }
        drop(q);
        for ch in kept {
            t.execute("INSERT OR IGNORE INTO chapter(title,key,sid,num,name,grp,at,ord) VALUES(?1,?2,?3,?4,?5,?6,?7,coalesce((SELECT max(ord) FROM chapter WHERE title=?1 AND num<?4), -1))",
                params![id, ch.key(), ch.sid, ch.num, ch.name, ch.grp, ch.at])?;
        }
        t.execute(
            "INSERT INTO progress(title,key,page,pages,done,at) SELECT e.title, c.key, 0, 0, 1, e.touched
             FROM entry e JOIN chapter c ON c.title=e.title WHERE e.title=?1 AND e.upto IS NOT NULL AND coalesce(c.num,0)<=e.upto
             ON CONFLICT DO UPDATE SET done=1", [id])?;
        // The last chapter read stays known, also when this source does not have it. settle() needs it.
        let upto: Option<f64> = t.query_row("SELECT upto FROM entry WHERE title=?", [id], |r| r.get(0)).optional()?.flatten();
        if let Some(u) = upto.filter(|u| *u < ALL) {
            t.execute("INSERT INTO progress(title,key,page,pages,done,at) VALUES(?,?,0,0,1,?) ON CONFLICT DO UPDATE SET done=1", params![id, u.to_string(), now()])?;
        }
        t.execute("UPDATE entry SET upto=NULL WHERE title=?", [id])?;
        settle(&t, id)?;
    }
    t.commit()
}

/// Every chapter read: Reading becomes Completed. An unread chapter in a Completed title (a new release): back to Reading.
pub fn settle(c: &Connection, id: i64) -> Result<()> {
    let (total, unread): (i64, i64) = c.query_row(
        "SELECT count(*), count(*) FILTER (WHERE coalesce(p.done,0)=0) FROM chapter c
         LEFT JOIN progress p ON p.title=c.title AND p.key=c.key WHERE c.title=?",
        [id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    if total == 0 { return Ok(()); }
    if unread == 0 {
        // A source that ends before the last chapter read elsewhere is behind: that is not the end of the title.
        c.execute("UPDATE entry SET shelf='completed', fresh=0 WHERE title=?1 AND shelf='reading'
            AND coalesce((SELECT max(CAST(key AS REAL)) FROM progress WHERE title=?1 AND done), 0)
              <= coalesce((SELECT max(num) FROM chapter WHERE title=?1), 1e9)", [id])?;
    } else {
        c.execute("UPDATE entry SET shelf='reading', fresh=1, touched=? WHERE title=? AND shelf='completed'", params![now(), id])?;
    }
    Ok(())
}

/// Saves a page. Reading puts a title on the Reading shelf by itself, and the last page finishes the chapter.
pub fn read_page(c: &mut Connection, id: i64, key: &str, page: i64, pages: i64) -> Result<()> {
    let t = c.transaction()?;
    t.execute(
        "INSERT INTO progress(title,key,page,pages,done,at) VALUES(?1,?2,?3,?4,?5,?6)
         ON CONFLICT DO UPDATE SET page=?3, pages=?4, done=max(done,?5), at=?6",
        params![id, key, page, pages, page + 1 >= pages, now()])?;
    t.execute(
        "INSERT INTO entry(title,shelf,touched) VALUES(?1,'reading',?2)
         ON CONFLICT DO UPDATE SET touched=?2, fresh=0, shelf=iif(shelf='watchlist','reading',shelf)", params![id, now()])?;
    settle(&t, id)?;
    t.commit()
}

/// Marks chapters read or unread by hand.
pub fn mark(c: &mut Connection, id: i64, keys: &[&str], done: bool) -> Result<()> {
    let t = c.transaction()?;
    let keys = json!(keys).to_string();
    if done {
        t.execute("INSERT INTO progress(title,key,page,pages,done,at) SELECT title,key,0,0,1,?3 FROM chapter
            WHERE title=?1 AND key IN (SELECT value FROM json_each(?2)) ON CONFLICT DO UPDATE SET done=1, at=excluded.at", params![id, keys, now()])?;
    } else {
        t.execute("DELETE FROM progress WHERE title=? AND key IN (SELECT value FROM json_each(?))", params![id, keys])?;
    }
    // Reading order matters for a title that was not on a shelf, or only planned: it is being read now.
    if done {
        t.execute("INSERT INTO entry(title,shelf,touched) VALUES(?1,'reading',?2)
            ON CONFLICT DO UPDATE SET shelf=iif(shelf='watchlist','reading',shelf), fresh=0", params![id, now()])?;
    }
    settle(&t, id)?;
    t.execute("UPDATE entry SET fresh=0 WHERE title=?", [id])?;
    t.commit()
}

/// Puts a title on a shelf by hand; an empty shelf takes it off (its progress stays, so adding it again continues).
pub fn shelve(c: &mut Connection, id: i64, shelf: &str) -> Result<()> {
    if shelf.is_empty() {
        c.execute("DELETE FROM entry WHERE title=?", [id])?;
        return Ok(());
    }
    let t = c.transaction()?;
    let known: i64 = t.query_row("SELECT count(*) FROM chapter WHERE title=?", [id], |r| r.get(0))?;
    // Completed by hand means every chapter so far is read. Without that, the next check would move it back.
    let upto = (shelf == "completed" && known == 0).then_some(ALL);
    t.execute("INSERT INTO entry(title,shelf,touched,upto) VALUES(?1,?2,?3,?4)
        ON CONFLICT DO UPDATE SET shelf=?2, touched=?3, upto=coalesce(?4, nullif(upto, 1e9)), fresh=0", params![id, shelf, now(), upto])?;
    if shelf == "completed" {
        t.execute("INSERT INTO progress(title,key,page,pages,done,at) SELECT title, key, 0, 0, 1, ?2 FROM chapter WHERE title=?1
            ON CONFLICT DO UPDATE SET done=1", params![id, now()])?;
    }
    t.commit()
}

/// One imported title. `alts`: its other names. `md`: its MangaDex id, or empty. `read`: finished chapter numbers. `upto`: every chapter up to this number is read.
pub struct Import { pub name: String, pub alts: Vec<String>, pub md: String, pub author: String, pub shelf: &'static str, pub read: Vec<(f64, bool, i64, i64)>, pub upto: Option<f64>, pub touched: i64 }

/// Adds imported titles without a source; the matcher in main.rs then finds one. Never moves a title that is already on a shelf.
pub fn import(c: &mut Connection, list: &[Import]) -> Result<usize> {
    let t = c.transaction()?;
    let mut n = 0;
    // The same title may already be on a shelf from an earlier import that found its source.
    let mut have: std::collections::HashSet<String> = t.prepare("SELECT t.name FROM entry e JOIN title t ON t.id=e.title")?
        .query_map([], |r| r.get::<_, String>(0))?.flatten().map(|n| crate::sources::plain(&n)).collect();
    for i in list {
        let mut f = Found { sid: crate::sources::plain(&i.name), name: i.name.clone(), author: i.author.clone(), ..Default::default() };
        if f.sid.is_empty() || !have.insert(f.sid.clone()) { continue; }
        // Without a source, the description holds the other names. The matcher searches for them too.
        let src = if i.md.is_empty() { f.descr = i.alts.join("\n"); "none" } else { f.sid = i.md.clone(); "md" };
        let id = upsert(&t, src, &f)?;
        // A source title can be on a shelf under another name: it stays there.
        if t.execute("INSERT INTO entry(title,shelf,touched,upto) VALUES(?,?,?,?) ON CONFLICT DO NOTHING", params![id, i.shelf, i.touched, i.upto])? == 0 { continue; }
        t.execute("UPDATE title SET checked=0 WHERE id=?", [id])?; // the next check reads its chapters
        for (num, done, page, pages) in &i.read {
            t.execute("INSERT OR REPLACE INTO progress(title,key,page,pages,done,at) VALUES(?,?,?,?,?,?)",
                params![id, num.to_string(), page, pages, done, i.touched])?;
        }
        n += 1;
    }
    t.commit()?;
    Ok(n)
}

/// Moves the shelf place and progress to the same title at another source. Chapters match by number.
/// If that title is already on a shelf, it stays there; the higher number of read chapters counts.
pub fn link(c: &mut Connection, from: i64, to: i64) -> Result<()> {
    if from == to { return Ok(()); }
    let t = c.transaction()?;
    t.execute("INSERT INTO progress(title,key,page,pages,done,at) SELECT ?2,key,page,pages,done,at FROM progress WHERE title=?1
        ON CONFLICT DO UPDATE SET done=max(done,excluded.done)", params![from, to])?;
    t.execute("INSERT INTO entry(title,shelf,touched,upto) SELECT ?2,shelf,touched,
          CASE WHEN upto IS NULL AND shelf='completed' THEN coalesce((SELECT max(CAST(key AS REAL)) FROM progress WHERE title=?1 AND done), 1e9) ELSE upto END
        FROM entry WHERE title=?1 ON CONFLICT DO UPDATE SET upto=coalesce(max(upto,excluded.upto),upto,excluded.upto)", params![from, to])?;
    // Saved chapters go with the title, and so do their places in the list: the new source may not have them.
    t.execute("INSERT OR IGNORE INTO chapter(title,key,sid,num,name,grp,at,ord) SELECT ?2,key,sid,num,name,grp,at,ord FROM chapter
        WHERE title=?1 AND key IN (SELECT key FROM saved WHERE title=?1 AND state='done')", params![from, to])?;
    t.execute("UPDATE OR IGNORE saved SET title=?2 WHERE title=?1", params![from, to])?;
    t.execute("DELETE FROM progress WHERE title=?", [from])?;
    t.execute("DELETE FROM entry WHERE title=?", [from])?;
    t.commit()
}

/// next: the first unread chapter after the last finished one, or the chapter that is open now. Counts first, then one search per title.
const SHELF: &str =
        "WITH n AS (SELECT e.title, count(*) total, sum(coalesce(p.done,0)=0) unread, max(iif(p.done=1, c.ord, -1)) last,
             max(iif(p.done=0, p.at, NULL)) open
           FROM entry e JOIN chapter c ON c.title=e.title LEFT JOIN progress p ON p.title=c.title AND p.key=c.key GROUP BY e.title),
         k AS (SELECT n.*, (SELECT key FROM (SELECT c.key, c.ord, p.at IS NOT n.open other, c.ord<n.last before
             FROM chapter c LEFT JOIN progress p ON p.title=c.title AND p.key=c.key WHERE c.title=n.title AND coalesce(p.done,0)=0)
             ORDER BY other, before, ord LIMIT 1) next FROM n)
         SELECT t.id, t.name, t.kind, t.source, e.shelf, e.fresh, e.touched, t.cover<>'', coalesce(k.total,0), coalesce(k.unread,0),
           k.next, c.num, c.name, coalesce(p.page,0), coalesce(p.pages,0)
         FROM entry e JOIN title t ON t.id=e.title LEFT JOIN k ON k.title=t.id
         LEFT JOIN chapter c ON c.title=k.title AND c.key=k.next LEFT JOIN progress p ON p.title=k.title AND p.key=k.next
         ORDER BY e.touched DESC";

pub fn shelf(c: &Connection) -> Result<Value> {
    let mut q = c.prepare(SHELF)?;
    let rows = q.query_map([], |r| Ok(json!({
        "id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?, "kind": r.get::<_, String>(2)?, "source": r.get::<_, String>(3)?,
        "shelf": r.get::<_, String>(4)?, "fresh": r.get::<_, bool>(5)?, "touched": r.get::<_, i64>(6)?, "cover": r.get::<_, bool>(7)?,
        "total": r.get::<_, i64>(8)?, "unread": r.get::<_, i64>(9)?,
        "next": r.get::<_, Option<String>>(10)?.map(|k| json!({ "key": k, "num": r.get::<_, Option<f64>>(11).ok().flatten(),
            "name": r.get::<_, String>(12).unwrap_or_default(), "page": r.get::<_, i64>(13).unwrap_or(0), "pages": r.get::<_, i64>(14).unwrap_or(0) })),
    })))?.collect::<Result<Vec<_>>>()?;
    Ok(Value::Array(rows))
}

/// The shelf of each of these titles; a title that is on none is left out.
pub fn shelves(c: &Connection, ids: &[i64]) -> Result<HashMap<i64, String>> {
    c.prepare("SELECT title, shelf FROM entry WHERE title IN (SELECT value FROM json_each(?))")?
        .query_map([json!(ids).to_string()], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
}

const CHAPTERS: &str = "SELECT c.key,c.num,c.name,c.grp,c.at,coalesce(p.done,0),coalesce(p.page,0),coalesce(p.pages,0) FROM chapter c
    LEFT JOIN progress p ON p.title=c.title AND p.key=c.key WHERE c.title=? ORDER BY c.ord";
/// The title on a shelf that was checked longest ago. ?1: now, ?2: seconds between checks.
pub const DUE: &str = "SELECT id, source, sid, name FROM title t WHERE source<>'none' AND EXISTS(SELECT 1 FROM entry WHERE title=t.id)
    AND checked < CASE source WHEN 'pg' THEN 1 ELSE ?1-?2 END ORDER BY checked LIMIT 1";
/// Titles that were only looked at in search results do not stay.
pub const OLD: &str = "DELETE FROM title WHERE seen<? AND id NOT IN (SELECT title FROM entry) AND id NOT IN (SELECT title FROM progress) AND id NOT IN (SELECT title FROM saved)";

pub fn chapters(c: &Connection, id: i64) -> Result<Vec<Value>> {
    c.prepare(CHAPTERS)?
        .query_map([id], |r| Ok(json!({ "key": r.get::<_, String>(0)?, "num": r.get::<_, Option<f64>>(1)?, "name": r.get::<_, String>(2)?,
            "grp": r.get::<_, String>(3)?, "at": r.get::<_, String>(4)?, "done": r.get::<_, bool>(5)?, "page": r.get::<_, i64>(6)?, "pages": r.get::<_, i64>(7)? })))?
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(n: f64) -> Chap { Chap { sid: format!("s{n}"), num: Some(n), ..Default::default() } }
    fn setup() -> (Connection, i64) {
        let c = open(":memory:").unwrap();
        let id = upsert(&c, "md", &Found { sid: "a".into(), name: "A".into(), ..Default::default() }).unwrap();
        (c, id)
    }
    fn on(c: &Connection, id: i64) -> (String, bool) {
        c.query_row("SELECT shelf, fresh FROM entry WHERE title=?", [id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
    }

    #[test]
    fn shelves_move_by_themselves() {
        let (mut c, id) = setup();
        set_chapters(&mut c, id, &[ch(1.0), ch(2.0)]).unwrap();
        shelve(&mut c, id, "watchlist").unwrap();
        read_page(&mut c, id, "1", 0, 3).unwrap();
        assert_eq!(on(&c, id).0, "reading");
        read_page(&mut c, id, "1", 2, 3).unwrap();
        assert_eq!(on(&c, id).0, "reading");
        read_page(&mut c, id, "2", 2, 3).unwrap();
        assert_eq!(on(&c, id).0, "completed");
        // The same list again changes nothing, a new chapter moves it back, and reading that one completes it again.
        set_chapters(&mut c, id, &[ch(1.0), ch(2.0)]).unwrap();
        assert_eq!(on(&c, id), ("completed".into(), false));
        set_chapters(&mut c, id, &[ch(1.0), ch(2.0), ch(3.0)]).unwrap();
        assert_eq!(on(&c, id), ("reading".into(), true));
        assert_eq!(shelf(&c).unwrap()[0]["next"]["key"], "3");
        // An empty answer from the source loses nothing.
        set_chapters(&mut c, id, &[]).unwrap();
        read_page(&mut c, id, "3", 0, 1).unwrap();
        assert_eq!(on(&c, id), ("completed".into(), false));
    }

    // The shelf query as it was before it read each chapter only once: slow, but easy to check by eye.
    const SLOW_SHELF: &str =
        "WITH ch AS (SELECT c.title, c.key, c.num, c.name, c.ord, p.done, p.page, p.pages, p.at FROM entry e JOIN chapter c ON c.title=e.title
                     LEFT JOIN progress p ON p.title=c.title AND p.key=c.key)
         SELECT t.id, t.name, t.kind, t.source, e.shelf, e.fresh, e.touched, t.cover<>'',
           (SELECT count(*) FROM ch WHERE title=t.id), (SELECT count(*) FROM ch WHERE title=t.id AND coalesce(done,0)=0),
           n.key, n.num, n.name, coalesce(n.page,0), coalesce(n.pages,0)
         FROM entry e JOIN title t ON t.id=e.title
         LEFT JOIN ch n ON n.title=t.id AND n.key=(SELECT key FROM ch x WHERE x.title=t.id AND coalesce(x.done,0)=0
            ORDER BY x.at IS NULL, x.at DESC, x.ord < coalesce((SELECT max(ord) FROM ch y WHERE y.title=x.title AND y.done=1), -1), x.ord LIMIT 1)";

    fn big() -> Connection {
        let mut c = open(":memory:").unwrap();
        for t in 0..100i64 {
            let id = upsert(&c, "md", &Found { sid: t.to_string(), name: format!("T{t}"), ..Default::default() }).unwrap();
            let l: Vec<Chap> = (0..if t % 9 == 0 { 0 } else { t * 2 }).map(|n| ch(n as f64)).collect();
            set_chapters(&mut c, id, &l).unwrap();
            shelve(&mut c, id, ["reading", "watchlist", "completed"][t as usize % 3]).unwrap();
            // Holes, open chapters and equal times.
            for n in 0..t * 2 {
                let k = (n as f64).to_string();
                if (n * 7 + t) % 5 < 2 { mark(&mut c, id, &[k.as_str()], n % 4 != 0).unwrap(); }
                if t % 4 == 1 && n % 11 == 3 { read_page(&mut c, id, &k, 1, 9).unwrap(); }
            }
        }
        c
    }

    #[test]
    fn the_fast_shelf_query_gives_the_same_answer() {
        let c = big();
        let new = shelf(&c).unwrap();
        let mut old: Vec<(i64, i64, i64, Option<String>)> = c.prepare(SLOW_SHELF).unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(8)?, r.get(9)?, r.get(10)?))).unwrap().map(Result::unwrap).collect();
        let mut new: Vec<_> = new.as_array().unwrap().iter()
            .map(|t| (t["id"].as_i64().unwrap(), t["total"].as_i64().unwrap(), t["unread"].as_i64().unwrap(), t["next"]["key"].as_str().map(str::to_string))).collect();
        old.sort(); new.sort();
        assert_eq!(new.len(), 100);
        assert!(new.iter().filter(|t| t.3.is_some()).count() > 50);
        assert_eq!(new, old);
    }

    #[test]
    fn searched_and_sorted_columns_use_an_index() {
        let c = big();
        let plan = |q: &str| c.prepare(&format!("EXPLAIN QUERY PLAN {q}")).unwrap().raw_query().mapped(|r| r.get::<_, String>(3)).map(Result::unwrap).collect::<Vec<_>>().join("; ");
        for (q, index) in [
            (CHAPTERS, "chapter_ord"),
            (DUE, "title_checked"),
            (OLD, "title_seen"),
            (SHELF, "entry_touched"),
        ] {
            let p = plan(q);
            assert!(p.contains(index), "{q}: {p}");
        }
    }

    #[test]
    fn going_back_a_page_keeps_a_chapter_read() {
        let (mut c, id) = setup();
        set_chapters(&mut c, id, &[ch(1.0)]).unwrap();
        read_page(&mut c, id, "1", 4, 5).unwrap();
        read_page(&mut c, id, "1", 1, 5).unwrap();
        assert_eq!(on(&c, id).0, "completed");
    }

    #[test]
    fn watchlist_stays_and_completed_by_hand_waits_for_news() {
        let (mut c, id) = setup();
        shelve(&mut c, id, "watchlist").unwrap();
        set_chapters(&mut c, id, &[ch(1.0)]).unwrap();
        assert_eq!(on(&c, id).0, "watchlist");
        let b = upsert(&c, "md", &Found { sid: "b".into(), name: "B".into(), ..Default::default() }).unwrap();
        shelve(&mut c, b, "completed").unwrap(); // before the chapters are known
        set_chapters(&mut c, b, &[ch(1.0), ch(2.0)]).unwrap();
        assert_eq!(on(&c, b).0, "completed");
        set_chapters(&mut c, b, &[ch(1.0), ch(2.0), ch(3.0)]).unwrap();
        assert_eq!(on(&c, b).0, "reading");
    }

    #[test]
    fn a_shelf_change_keeps_imported_progress() {
        let (mut c, id) = setup();
        c.execute("INSERT INTO entry(title,shelf,touched,upto) VALUES(?,'reading',1,2)", [id]).unwrap();
        shelve(&mut c, id, "watchlist").unwrap();
        mark(&mut c, id, &["no such chapter"], true).unwrap();
        set_chapters(&mut c, id, &[ch(1.0), ch(2.0), ch(3.0)]).unwrap();
        assert_eq!(chapters(&c, id).unwrap().iter().filter(|x| x["done"] == true).count(), 2);
        assert_eq!(c.query_row("SELECT count(*) FROM progress", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
    }

    #[test]
    fn import_then_link_keeps_progress() {
        let (mut c, id) = setup();
        let mk = |name: &str, shelf, read: Vec<(f64, bool, i64, i64)>, upto| Import { name: name.into(), alts: vec![], md: String::new(), author: String::new(), shelf, read, upto, touched: 5 };
        let list = [mk("A!", "completed", vec![(1.0, true, 0, 0), (2.0, true, 0, 0)], None), mk("B", "reading", vec![], Some(10.5))];
        assert_eq!(import(&mut c, &list).unwrap(), 2);
        assert_eq!(import(&mut c, &list).unwrap(), 0);
        let from: i64 = c.query_row("SELECT id FROM title WHERE sid='a' AND source='none'", [], |r| r.get(0)).unwrap();
        link(&mut c, from, id).unwrap();
        // Chapter 1.5 was never in the backup, but the title was finished, so it does not count as new. Chapter 3 does.
        set_chapters(&mut c, id, &[ch(1.0), ch(1.5), ch(2.0)]).unwrap();
        assert_eq!(on(&c, id).0, "completed");
        set_chapters(&mut c, id, &[ch(1.0), ch(1.5), ch(2.0), ch(3.0)]).unwrap();
        assert_eq!(on(&c, id), ("reading".into(), true));
        let b: i64 = c.query_row("SELECT id FROM title WHERE sid='b'", [], |r| r.get(0)).unwrap();
        set_chapters(&mut c, b, &[ch(10.0), ch(10.5), ch(11.0)]).unwrap();
        assert_eq!(chapters(&c, b).unwrap().iter().filter(|x| x["done"] == true).count(), 2);
    }

    #[test]
    fn a_source_that_is_behind_does_not_complete_a_title() {
        let (mut c, id) = setup();
        let i = Import { name: "A".into(), alts: vec![], md: "a".into(), author: String::new(), shelf: "reading", read: (1..=9).map(|n| (n as f64, true, 0, 0)).collect(), upto: None, touched: 5 };
        assert_eq!(import(&mut c, &[i]).unwrap(), 1);
        set_chapters(&mut c, id, &[ch(1.0), ch(2.0)]).unwrap();
        assert_eq!(on(&c, id).0, "reading");
        set_chapters(&mut c, id, &(1..=9).map(|n| ch(n as f64)).collect::<Vec<_>>()).unwrap();
        assert_eq!(on(&c, id).0, "completed");
        // The same for a typed "B | 65".
        let i = Import { name: "B".into(), alts: vec![], md: "b".into(), author: String::new(), shelf: "reading", read: vec![], upto: Some(65.0), touched: 5 };
        import(&mut c, &[i]).unwrap();
        let b: i64 = c.query_row("SELECT id FROM title WHERE sid='b'", [], |r| r.get(0)).unwrap();
        set_chapters(&mut c, b, &[ch(1.0), ch(2.0)]).unwrap();
        assert_eq!(on(&c, b).0, "reading");
    }

    #[test]
    fn a_saved_chapter_outlives_its_source() {
        let (mut c, id) = setup();
        let keys = |c: &Connection, id| chapters(c, id).unwrap().iter().map(|x| x["key"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        set_chapters(&mut c, id, &[ch(1.0), ch(2.0), ch(3.0)]).unwrap();
        c.execute("INSERT INTO saved(title,key,state,file) VALUES(?1,'2','done','a.cbz'), (?1,'3','wait','')", [id]).unwrap();
        // The source drops 2, which is saved, and 3, which only waits.
        set_chapters(&mut c, id, &[ch(1.0), ch(4.0)]).unwrap();
        assert_eq!(keys(&c, id), ["1", "2", "4"]);
        // The title moves to a source that does not have it.
        let to = upsert(&c, "sw:1", &Found { sid: "b".into(), name: "A".into(), ..Default::default() }).unwrap();
        link(&mut c, id, to).unwrap();
        set_chapters(&mut c, to, &[ch(1.0), ch(5.0)]).unwrap();
        assert_eq!(keys(&c, to), ["1", "2", "5"]);
        // Search results that nobody opened go after a month, but not a title with saved chapters.
        c.execute(OLD, [now() + 9]).unwrap();
        assert!(title(&c, to).unwrap().is_some() && title(&c, id).unwrap().is_none());
    }

    #[test]
    fn link_does_not_move_a_title_that_is_on_a_shelf() {
        let (mut c, id) = setup();
        shelve(&mut c, id, "reading").unwrap();
        let other = upsert(&c, "none", &Found { sid: "x".into(), name: "X".into(), ..Default::default() }).unwrap();
        shelve(&mut c, other, "watchlist").unwrap();
        c.execute("UPDATE entry SET upto=2 WHERE title=?", [other]).unwrap();
        link(&mut c, other, id).unwrap();
        assert_eq!(on(&c, id).0, "reading");
        set_chapters(&mut c, id, &[ch(1.0), ch(2.0), ch(3.0)]).unwrap();
        assert_eq!(chapters(&c, id).unwrap().iter().filter(|x| x["done"] == true).count(), 2);
    }
}
