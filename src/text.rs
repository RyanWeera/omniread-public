// Turns books (HTML, EPUB, plain text) into safe chapters: only bare tags from KEEP come out, never an attribute.
use std::io::Read;

pub type Section = (String, String); // heading, HTML
const KEEP: [&str; 22] = ["p", "br", "hr", "em", "i", "b", "strong", "u", "s", "sub", "sup", "small", "blockquote", "ul", "ol", "li", "h1", "h2", "h3", "h4", "pre", "div"];
const DROP: [&str; 10] = ["head", "script", "style", "svg", "math", "iframe", "object", "template", "noscript", "textarea"];

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Byte position of `needle` in ASCII-lower-cased `low`, from `from`.
fn find(low: &str, needle: &str, from: usize) -> Option<usize> {
    low.get(from..)?.find(needle).map(|i| i + from)
}

pub fn clean(html: &str) -> String {
    let low = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut i = 0;
    while i < html.len() {
        let Some(lt) = find(&low, "<", i) else { out.push_str(&html[i..].replace('>', "&gt;")); break };
        out.push_str(&html[i..lt].replace('>', "&gt;"));
        if low[lt..].starts_with("<!--") {
            i = find(&low, "-->", lt).map_or(html.len(), |e| e + 3);
            continue;
        }
        let close = low[lt + 1..].starts_with('/');
        let start = lt + 1 + close as usize;
        let name: String = low[start..].chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        if name.is_empty() && !low[start..].starts_with(['!', '?']) { out.push_str("&lt;"); i = lt + 1; continue; }
        let Some(gt) = find(&low, ">", lt) else { break };
        i = gt + 1;
        if DROP.contains(&name.as_str()) && !close && !low[..gt].ends_with('/') {
            i = find(&low, &format!("</{name}"), i).and_then(|e| find(&low, ">", e)).map_or(html.len(), |e| e + 1);
        } else if KEEP.contains(&name.as_str()) {
            out.push_str(if close { "</" } else { "<" });
            out.push_str(&name);
            out.push('>');
        }
    }
    out
}

/// The words of a piece of HTML, without tags.
pub fn words(html: &str) -> String {
    let (mut out, mut tag) = (String::new(), false);
    for c in html.chars() {
        match c { '<' => { tag = true; out.push(' ') } '>' if tag => tag = false, _ if !tag => out.push(c), _ => {} }
    }
    let s = out.split_whitespace().collect::<Vec<_>>().join(" ");
    s.replace("&nbsp;", " ").replace("&quot;", "\"").replace("&#39;", "'").replace("&#039;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

fn heading(s: &str) -> String { s.chars().take(90).collect::<String>().trim().to_string() }

/// The name of a chapter, without what scanned books put in the same heading: page numbers in braces and picture captions.
fn chapter(s: &str) -> String {
    let s = s.split('{').map(|p| p.split_once('}').map_or(p, |x| x.1)).collect::<String>();
    let s = match s.rsplit_once("CHAPTER") { Some((_, n)) if !n.trim().is_empty() => format!("Chapter {}", n.trim()), _ => s };
    heading(&s).trim_end_matches('.').to_string()
}

/// Splits a cleaned book at its chapter headings: the highest heading level that is used at least three times.
pub fn split(html: &str) -> Vec<Section> {
    let html = clean(html);
    let Some(tag) = ["<h1>", "<h2>", "<h3>"].into_iter().find(|t| html.matches(t).count() >= 3) else {
        return if words(&html).is_empty() { vec![] } else { vec![("Full text".into(), html)] };
    };
    let mut cuts: Vec<usize> = html.match_indices(tag).map(|(i, _)| i).collect();
    cuts.push(html.len());
    let mut out: Vec<Section> = vec![];
    let mut carry = html[..cuts[0]].to_string(); // title page and part titles go in front of the next chapter
    for w in cuts.windows(2) {
        let part = &html[w[0]..w[1]];
        let end = part.find(&format!("</{}", &tag[1..])).unwrap_or(part.len());
        let mut name = chapter(&words(&part[..end]));
        if ["contents", "table of contents"].contains(&name.to_lowercase().as_str()) { continue; }
        if name.is_empty() {
            if let Some(l) = out.last_mut() { l.1.push_str(&std::mem::take(&mut carry)); l.1.push_str(part); continue; }
            name = "Front matter".into();
        }
        carry.push_str(part);
        if words(&part[end..]).len() < 200 { continue; }
        out.push((name, std::mem::take(&mut carry)));
    }
    match out.last_mut() { Some(l) => l.1.push_str(&carry), None => out.push(("Full text".into(), carry)) }
    out
}

/// A Project Gutenberg page without its licence header and footer (the reader links to the source page).
pub fn gutenberg(html: &str) -> Vec<Section> {
    let from = html.find("id=\"pg-start-separator\"").and_then(|i| html[i..].find("</header>").or(html[i..].find("</section>")).map(|e| i + e)).unwrap_or(0);
    let to = html.find("id=\"pg-footer\"").and_then(|i| html[..i].rfind('<')).unwrap_or(html.len());
    split(if from < to { &html[from..to] } else { html })
}

pub fn txt(s: &str) -> Vec<Section> {
    let html: String = s.replace('\r', "").split("\n\n").map(str::trim).filter(|p| !p.is_empty()).map(|p| {
        let l = p.to_lowercase();
        let is_head = p.len() < 90 && !p.contains('\n') && ["chapter ", "prologue", "epilogue", "part "].iter().any(|w| l.starts_with(w));
        if is_head { format!("<h2>{}</h2>", esc(p)) } else { format!("<p>{}</p>", esc(p)) }
    }).collect();
    split(&html)
}

type Zip = zip::ZipArchive<std::fs::File>;

fn entry(z: &mut Zip, name: &str) -> Option<String> {
    let mut b = vec![];
    z.by_name(name).ok()?.take(20 << 20).read_to_end(&mut b).ok()?;
    Some(String::from_utf8_lossy(&b).into_owned())
}

fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let i = tag.find(&format!(" {name}=")).map(|i| i + name.len() + 2)?;
    let q = tag[i..].chars().next().filter(|c| "\"'".contains(*c))?;
    tag[i + 1..].split(q).next()
}

/// The chapters of an EPUB, in spine order. Empty when it holds only pictures (then it is read like a CBZ).
pub fn epub(z: &mut Zip) -> Vec<Section> {
    let Some(opf_path) = entry(z, "META-INF/container.xml").and_then(|c| c.split("<rootfile").skip(1).find_map(|t| attr(t.split('>').next()?, "full-path").map(str::to_string))) else { return vec![] };
    let opf = entry(z, &opf_path).unwrap_or_default().replace(['\n', '\t', '\r'], " ");
    let dir = opf_path.rsplit_once('/').map_or(String::new(), |(d, _)| format!("{d}/"));
    let items: Vec<(&str, &str)> = opf.split("<item").skip(1).filter(|t| t.starts_with(' ')).filter_map(|t| { let t = t.split('>').next()?; Some((attr(t, "id")?, attr(t, "href")?)) }).collect();
    let spine: Vec<String> = opf.split("<itemref").skip(1).filter_map(|t| attr(t.split('>').next()?, "idref"))
        .filter_map(|id| items.iter().find(|(i, _)| *i == id)).map(|(_, h)| format!("{dir}{}", unquote(h))).collect();
    let mut out: Vec<Section> = vec![];
    let mut size = 0;
    for p in spine {
        if size > 64 << 20 { break; } // a spine can name one large part many times
        let Some(raw) = entry(z, &p) else { continue };
        size += raw.len();
        let html = clean(&raw);
        if words(&html).len() < 200 { continue; }
        let name = ["h1", "h2", "h3"].iter().find_map(|h| Some(words(html.split(&format!("<{h}>")).nth(1)?.split("</").next()?))).filter(|n| !n.is_empty());
        out.push((heading(&name.unwrap_or(format!("Part {}", out.len() + 1))), html));
    }
    out
}

pub fn unquote(s: &str) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), vec![], 0);
    while i < b.len() {
        match (b[i], b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(v)) => { out.push(v); i += 3 }
            (c, _) => { out.push(c); i += 1 }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_active_survives() {
        assert_eq!(words("<b>dragon&#039;s</b> &#39;x&#39;"), "dragon's 'x'");
        let h = clean("<p onclick=x()>Hi <script>alert('<p>')</script><img src=x onerror=y><a href='javascript:z'>there</a> 1 < 2 &amp; <SVG/onload=q><b>B</b></svg></P><scr<script>ipt>");
        assert!(!h.contains("onclick") && !h.contains("alert") && !h.contains("img") && !h.contains("javascript") && !h.contains("onload"), "{h}");
        assert!(h.starts_with("<p>Hi there 1 &lt; 2 &amp;"), "{h}");
        for t in h.split('<').skip(1) { assert!(KEEP.contains(&t.trim_start_matches('/').split('>').next().unwrap()), "{h}"); }
    }

    #[test]
    fn book_splits_at_chapters() {
        let body = "word ".repeat(80);
        let s = split(&format!("<h1>Book</h1><h2>Contents</h2><p>x</p><h2>PART ONE</h2><h2>I</h2><p>{body}</p><h2>II</h2><p>{body}</p><h2>III &amp; é</h2><p>{body}</p>"));
        assert_eq!(s.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), ["I", "II", "III & é"]);
        assert!(s[0].1.contains("PART ONE"));
        let s = split(&format!("<h2>{{ix}}</h2><p>{body}</p><h2>{{xxv}}</h2><p>{body}</p><h2>Chapter I.</h2><p>{body}</p><h2>He rode a horse. CHAPTERII.</h2><p>{body}</p>"));
        assert_eq!(s.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), ["Front matter", "Chapter I", "Chapter II"]);
        assert_eq!(txt(&format!("Chapter 1\n\n{body}\n\nChapter 2\n\n{body}\n\nChapter 3\n\n{body}")).len(), 3);
    }
}
