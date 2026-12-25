// Optional: a Suwayomi server (SUWAYOMI_URL) runs Mihon/Tachiyomi extensions, one source for each site. It comes
// with none: the owner adds a repository on the More page.
use crate::sources::{Chap, Found, Res, WEB};
use serde_json::{json, Value};
use std::env;

fn base() -> Res<String> { env::var("SUWAYOMI_URL").ok().filter(|u| !u.trim().is_empty()).ok_or_else(|| "The extension server is not set up".into()) }

fn ask(query: &str, vars: Value) -> Res<Value> {
    let mut r = WEB.post(format!("{}/api/graphql", base()?)).header("Content-Type", "application/json").send(json!({ "query": query, "variables": vars }).to_string())
        .map_err(|e| format!("The extension server does not answer: {e}"))?;
    let mut v: Value = serde_json::from_slice(&r.body_mut().with_config().limit(64 << 20).read_to_vec().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    match v["errors"][0]["message"].as_str() { Some(m) => Err(m.rsplit("data (").next().and_then(|x| x.split_once(") : ")).map_or(m, |x| x.1).lines().next().unwrap_or("").chars().take(200).collect()), None => Ok(v["data"].take()) }
}

fn s(v: &Value) -> String { v.as_str().unwrap_or_default().to_string() }
fn id(sid: &str) -> Res<i64> { sid.parse().map_err(|_| "Bad id".into()) }
fn full(path: &Value) -> String { path.as_str().filter(|p| p.starts_with('/')).and_then(|p| Some(base().ok()? + p)).unwrap_or_default() }

pub fn sources() -> Res<Vec<Value>> {
    let v = ask("{ sources { nodes { id name lang } } }", json!({}))?;
    Ok(v["sources"]["nodes"].as_array().into_iter().flatten().filter(|x| x["lang"] == "en" || x["lang"] == "all")
        .map(|x| json!({ "id": format!("sw:{}", s(&x["id"])), "name": x["name"], "about": "From an extension" })).collect())
}

const MANGA: &str = "id title author description genre status thumbnailUrl";

fn found(m: &Value) -> Found {
    let g = m["genre"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(" ").to_lowercase();
    let status = s(&m["status"]).to_lowercase();
    Found { sid: m["id"].to_string(), name: s(&m["title"]), cover: full(&m["thumbnailUrl"]), descr: s(&m["description"]), author: s(&m["author"]),
        status: if status == "unknown" { String::new() } else { status.replace('_', " ") },
        kind: ["Webtoon", "Manhwa", "Manhua", "Manga", "Comic"].into_iter().find(|k| g.contains(&k.to_lowercase())).unwrap_or("").into(), alts: vec![] }
}

pub fn list(src: &str, what: &str, q: &str, page: u32) -> Res<Vec<Found>> {
    let n = src.strip_prefix("sw:").filter(|n| n.parse::<i64>().is_ok()).ok_or("No such source")?;
    let kind = match what { "search" => "SEARCH", "latest" => "LATEST", _ => "POPULAR" };
    let v = ask(&format!("mutation($i: FetchSourceMangaInput!) {{ fetchSourceManga(input: $i) {{ mangas {{ {MANGA} }} }} }}"),
        json!({ "i": { "source": n, "type": kind, "page": page + 1, "query": if what == "search" { json!(q) } else { Value::Null } } }))?;
    Ok(v["fetchSourceManga"]["mangas"].as_array().into_iter().flatten().map(found).collect())
}

pub fn details(sid: &str) -> Res<Found> {
    let v = ask(&format!("mutation($n: Int!) {{ fetchManga(input: {{ id: $n }}) {{ manga {{ {MANGA} }} }} }}"), json!({ "n": id(sid)? }))?;
    Ok(found(&v["fetchManga"]["manga"]))
}

pub fn chapters(sid: &str) -> Res<Vec<Chap>> {
    let v = ask("mutation($n: Int!) { fetchChapters(input: { mangaId: $n }) { chapters { id name chapterNumber scanlator sourceOrder } } }", json!({ "n": id(sid)? }))?;
    let mut l: Vec<&Value> = v["fetchChapters"]["chapters"].as_array().into_iter().flatten().collect();
    l.sort_by_key(|c| c["sourceOrder"].as_i64());
    // -1 means that the extension found no number.
    Ok(l.into_iter().map(|c| Chap { sid: c["id"].to_string(), num: c["chapterNumber"].as_f64().filter(|n| *n >= 0.0).map(|n| (n * 1000.0).round() / 1000.0), name: s(&c["name"]), grp: s(&c["scanlator"]), at: String::new() }).collect())
}

pub fn pages(ch: &str) -> Res<Vec<String>> {
    let v = ask("mutation($n: Int!) { fetchChapterPages(input: { chapterId: $n }) { pages } }", json!({ "n": id(ch)? }))?;
    Ok(v["fetchChapterPages"]["pages"].as_array().into_iter().flatten().map(full).collect())
}

pub fn extensions() -> Res<Value> {
    let v = ask("{ extensionStores { nodes { indexUrl } } extensions { nodes { pkgName name lang versionName isInstalled hasUpdate isObsolete } } }", json!({}))?;
    let repos: Vec<&Value> = v["extensionStores"]["nodes"].as_array().into_iter().flatten().map(|r| &r["indexUrl"]).collect();
    let l: Vec<Value> = v["extensions"]["nodes"].as_array().into_iter().flatten().filter(|e| e["isInstalled"] == true || e["lang"] == "en" || e["lang"] == "all")
        .map(|e| json!({ "id": e["pkgName"], "name": e["name"], "lang": e["lang"], "version": e["versionName"], "installed": e["isInstalled"], "update": e["hasUpdate"], "obsolete": e["isObsolete"] })).collect();
    Ok(json!({ "repos": repos, "extensions": l }))
}

pub fn change(what: &str, id: &str) -> Res<()> {
    let patch = |k: &str| ask("mutation($id: String!, $p: UpdateExtensionPatchInput!) { updateExtension(input: { id: $id, patch: $p }) { extension { pkgName } } }", json!({ "id": id, "p": { k: true } }));
    let reload = || ask("mutation { fetchExtensions(input: {}) { extensions { pkgName } } }", json!({}));
    match what {
        "repo" => { ask("mutation($u: String!) { addExtensionStore(input: { indexUrl: $u }) { extensionStore { indexUrl } } }", json!({ "u": id }))?; reload() }
        "unrepo" => { ask("mutation($u: String!) { removeExtensionStore(input: { indexUrl: $u }) { extensionStore { indexUrl } } }", json!({ "u": id }))?; reload() }
        "install" => patch("install"),
        "remove" => patch("uninstall"),
        "update" => patch("update"),
        _ => Err("Not possible".into()),
    }.map(|_| ())
}
