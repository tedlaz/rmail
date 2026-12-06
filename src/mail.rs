//! mbox reading: one pass to find the messages, each message parsed only when opened.
//! Greek written in Windows-1253 is recovered even when undeclared or declared as Latin-1.

use encoding_rs::{Encoding, WINDOWS_1252, WINDOWS_1253};
use mail_parser::{AddressList, HeaderForm, MessageParser, PartKind};
use memchr::memmem;

/// One message of the mailbox: where it is and what the list shows.
#[derive(Debug, Clone)]
pub struct Entry {
    pub start: usize,
    pub end: usize,
    pub from: String,
    pub to: String,
    pub subject: String,
    pub labels: String,
    pub date: String,
    pub timestamp: i64,
    pub sent: bool,
    pub search: String,
}

/// What the reading pane shows.
pub struct Body {
    /// StyledText markdown: of the HTML part, or of plain text with search matches to highlight.
    pub markdown: Option<String>,
    /// `text` is the HTML (for the browser), not plain text.
    pub is_html: bool,
    pub text: String,
    pub attachments: Vec<(String, Vec<u8>)>,
}

const SENT_LABELS: [&str; 4] = ["Απεσταλμένα", "[Gmail]/Sent Mail", "Sent", "Sent Mail"];

pub fn is_sent(labels: &str) -> bool {
    labels.split(',').any(|l| SENT_LABELS.contains(&l.trim()))
}

// ---------- Greek text ----------

/// Undeclared 8-bit bytes: UTF-8 if valid, else Windows-1253.
pub fn to_str(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(s) => s.to_owned(),
        Err(_) => WINDOWS_1253.decode_without_bom_handling(raw).0.into_owned(),
    }
}

/// Greek in 1253 read as Latin-1/1252 looks like "Ãåéá"; UTF-8 read that way looks like "Î“Îµ". Undo both.
pub fn fix_greek(s: &str) -> String {
    let letters = s.chars().filter(|c| c.is_alphabetic()).count();
    let latin = s.chars().filter(|c| ('\u{c0}'..='\u{ff}').contains(c)).count();
    // ponytail: ratio heuristic — real Western text has few accented letters, mis-read Greek is mostly them
    if letters == 0 || latin * 10 < letters * 3 {
        return s.to_owned();
    }
    let (bytes, _, unmappable) = WINDOWS_1252.encode(s);
    if unmappable {
        return s.to_owned();
    }
    to_str(&bytes)
}

/// Decode a body with its declared charset, distrusting the Latin family (often a lie for Greek mail).
pub fn decode(raw: &[u8], charset: Option<&str>) -> String {
    let label = charset.map(|c| c.trim().trim_start_matches("charset=").to_ascii_lowercase());
    let enc = label.as_deref().and_then(|l| Encoding::for_label(l.as_bytes()));
    match enc {
        // for_label maps iso-8859-1, latin1 and us-ascii to windows-1252
        None if label.is_none() => fix_greek(&to_str(raw)),
        Some(e) if e == WINDOWS_1252 => match std::str::from_utf8(raw) {
            Ok(s) => s.to_owned(),
            Err(_) => fix_greek(&WINDOWS_1252.decode_without_bom_handling(raw).0),
        },
        Some(e) => e.decode_without_bom_handling(raw).0.into_owned(),
        None => to_str(raw), // unknown charset name
    }
}

// ---------- mbox ----------

/// `f` over `items` on all cores, results in order; `progress(done, total)` now and then.
pub fn par_map<T: Sync, R: Send>(
    items: &[T],
    f: impl Fn(&T) -> R + Sync,
    progress: impl Fn(usize, usize) + Sync,
) -> Vec<R> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let n = items.len();
    let every = (n / 100).max(1);
    let done = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(4, |t| t.get());
    std::thread::scope(|s| {
        let parts: Vec<_> = items
            .chunks(n.div_ceil(threads).max(1))
            .map(|part| {
                let (f, done, progress) = (&f, &done, &progress);
                s.spawn(move || {
                    let out: Vec<R> = part
                        .iter()
                        .map(|x| {
                            let r = f(x);
                            let d = done.fetch_add(1, Ordering::Relaxed) + 1;
                            if d % every == 0 {
                                progress(d, n);
                            }
                            r
                        })
                        .collect();
                    out
                })
            })
            .collect();
        parts.into_iter().flat_map(|h| h.join().expect("worker panicked")).collect()
    })
}

const BLOCK: usize = 32 << 20;

/// Byte ranges of the messages (after each "From " line); the app goes through `index`.
#[cfg(test)]
pub fn split(data: &[u8], progress: impl Fn(usize, usize) + Sync) -> Vec<(usize, usize)> {
    split_map(data, BLOCK, |s, e| (s, e), progress)
}

/// `f(start, end)` for every message, in file order. The file is scanned in blocks on all cores
/// (a large one is read from disk in parallel), and each message is handed to `f` while its
/// block is still in memory.
fn split_map<R: Send>(
    data: &[u8],
    block: usize,
    f: impl Fn(usize, usize) -> R + Sync,
    progress: impl Fn(usize, usize) + Sync,
) -> Vec<R> {
    let blocks: Vec<usize> = (0..data.len()).step_by(block).collect();
    let per_block = |&a: &usize| spans_in(data, a, (a + block).min(data.len())).map(|(s, e)| f(s, e)).collect::<Vec<_>>();
    par_map(&blocks, per_block, progress).into_iter().flatten().collect()
}

/// The messages whose separator starts in `a..b`, each up to the next separator wherever that is.
fn spans_in(data: &[u8], a: usize, b: usize) -> impl Iterator<Item = (usize, usize)> + '_ {
    // ponytail: separator = "From " after a blank line; an unescaped body line like that would split a message
    let mut found = memmem::find_iter(&data[a..], b"\nFrom ")
        .map(move |i| a + i)
        .filter(|&i| data[..i].ends_with(b"\n") || data[..i].ends_with(b"\n\r"));
    let mut seps: Vec<usize> = Vec::new();
    if a == 0 && data.starts_with(b"From ") {
        seps.push(0);
    }
    let next = loop {
        match found.next() {
            Some(i) if i < b => seps.push(i + 1),
            other => break other.map_or(data.len(), |i| i + 1),
        }
    };
    let ends: Vec<usize> = seps.iter().skip(1).copied().chain([next]).collect();
    seps.into_iter().zip(ends).map(move |(s, end)| {
        let start = memchr::memchr(b'\n', &data[s..]).map_or(data.len(), |p| s + p + 1);
        (start, end.max(start))
    })
}

/// The message with its header block made UTF-8 (raw 1253 headers would otherwise be lost).
fn normalized(raw: &[u8]) -> Vec<u8> {
    let cut = memmem::find(raw, b"\n\n")
        .or_else(|| memmem::find(raw, b"\r\n\r\n").map(|p| p + 2))
        .map_or(raw.len(), |p| p + 1);
    let mut out = to_str(&raw[..cut]).into_bytes();
    out.extend_from_slice(&raw[cut..]);
    out
}

fn addresses(list: Option<AddressList>) -> String {
    let Some(list) = list else { return String::new() };
    list.mailboxes()
        .map(|m| match (m.name(), m.address()) {
            (Some(n), Some(a)) if !n.trim().is_empty() => format!("{} <{a}>", fix_greek(n.trim())),
            (_, Some(a)) => a.to_owned(),
            (Some(n), None) => fix_greek(n),
            (None, None) => String::new(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn entry(data: &[u8], start: usize, end: usize) -> Entry {
    let raw = &data[start..end];
    let head_end = memmem::find(raw, b"\n\n")
        .or_else(|| memmem::find(raw, b"\r\n\r\n"))
        .map_or(raw.len().min(64 * 1024), |p| p + 2);
    let head = normalized(&raw[..head_end.min(raw.len())]);
    let mut e = Entry {
        start,
        end,
        from: String::new(),
        to: String::new(),
        subject: String::new(),
        labels: String::new(),
        date: String::new(),
        timestamp: 0,
        sent: false,
        search: String::new(),
    };
    if let Some(msg) = MessageParser::new().parse_headers(&head) {
        e.from = addresses(msg.from());
        e.to = addresses(msg.to());
        e.subject = fix_greek(msg.subject().unwrap_or("").trim());
        e.labels = msg
            .headers()
            .get("X-Gmail-Labels")
            .and_then(|h| h.parse_as(HeaderForm::Text).value().as_text().map(fix_greek)) // RFC 2047 encoded
            .unwrap_or_default();
        if let Some(d) = msg.date() {
            e.timestamp = d.to_timestamp();
            e.date = format!("{:02}/{:02}/{:04} {:02}:{:02}", d.day, d.month, d.year, d.hour, d.minute);
        }
    }
    e.sent = is_sent(&e.labels);
    e.search = fold(&format!("{} {} {} {}", e.from, e.to, e.subject, e.labels));
    e
}

/// Text as the search compares it: no case, no Greek accents or diaeresis, final ς as σ.
pub fn fold(s: &str) -> String {
    s.chars().flat_map(fold_char).collect()
}

fn fold_char(c: char) -> impl Iterator<Item = char> {
    c.to_lowercase()
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c)) // accents written as separate marks
        .map(|c| match c {
            'ά' => 'α',
            'έ' => 'ε',
            'ή' => 'η',
            'ί' | 'ϊ' | 'ΐ' => 'ι',
            'ό' => 'ο',
            'ύ' | 'ϋ' | 'ΰ' => 'υ',
            'ώ' => 'ω',
            'ς' => 'σ',
            c => c,
        })
}

/// Where the folded query `q` occurs in `s`, as byte ranges of `s` itself.
pub fn find_folded(s: &str, q: &str) -> Vec<std::ops::Range<usize>> {
    if q.is_empty() {
        return Vec::new();
    }
    let (mut folded, mut origin) = (String::with_capacity(s.len()), Vec::with_capacity(s.len()));
    for (i, c) in s.char_indices() {
        for f in fold_char(c) {
            folded.push(f);
            origin.extend(std::iter::repeat_n(i, f.len_utf8())); // each folded byte → its source char
        }
    }
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    for (m, _) in folded.match_indices(q) {
        let start = origin[m];
        let last = origin[m + q.len() - 1];
        let end = last + s[last..].chars().next().map_or(0, char::len_utf8);
        if out.last().is_none_or(|r| r.end <= start) {
            out.push(start..end);
        }
    }
    out
}

fn charset(p: &mail_parser::MessagePart) -> Option<String> {
    p.content_type().and_then(|c| c.attribute("charset")).map(str::to_owned)
}

/// The message's text, folded for search; attachments left out.
pub fn search_text(data: &[u8], e: &Entry) -> String {
    // The text comes before the attachments: parsing only the start skips decoding (and reading) them.
    // ponytail: text past the first 256 KB of a message is not searched
    const TEXT_LIMIT: usize = 256 << 10;
    let mut raw = &data[e.start..e.end];
    if raw.len() > TEXT_LIMIT {
        raw = &raw[..memchr::memrchr(b'\n', &raw[..TEXT_LIMIT]).map_or(TEXT_LIMIT, |p| p + 1)];
    }
    let raw = normalized(raw);
    let Some(msg) = MessageParser::new().parse(&raw) else { return fold(&to_str(&raw)) };
    let text = if let Some(p) = msg.text_body().find(|p| matches!(p.kind(), PartKind::Text)) {
        decode(&p.decoded(), charset(&p).as_deref())
    } else if let Some(p) = msg.html_body().find(|p| matches!(p.kind(), PartKind::Html)) {
        mail_parser::decoders::html::html_to_text(&decode(&p.decoded(), charset(&p).as_deref()))
    } else {
        String::new()
    };
    fold(&text)
}

/// Every message's list entry, newest first.
pub fn index(data: &[u8], progress: impl Fn(usize, usize) + Sync) -> Vec<Entry> {
    let mut out = split_map(data, BLOCK, |s, e| entry(data, s, e), progress);
    out.sort_by_key(|e| std::cmp::Reverse(e.timestamp));
    out
}

/// The message for the reading pane, with the folded query `q` highlighted ("" for none).
pub fn read(data: &[u8], e: &Entry, q: &str) -> Body {
    let raw = normalized(&data[e.start..e.end]);
    let mut body = Body { markdown: None, is_html: false, text: String::new(), attachments: Vec::new() };
    let Some(msg) = MessageParser::new().parse(&raw) else {
        body.text = to_str(&raw);
        body.markdown = plain_highlighted(&body.text, q);
        return body;
    };
    if let Some(p) = msg.html_body().find(|p| matches!(p.kind(), PartKind::Html)) {
        let html = decode(&p.decoded(), charset(&p).as_deref());
        body.markdown = Some(html_to_markdown(&html, q));
        body.is_html = true;
        body.text = inline_cids(&html, &msg);
    } else if let Some(p) = msg.text_body().find(|p| matches!(p.kind(), PartKind::Text)) {
        body.text = decode(&p.decoded(), charset(&p).as_deref());
        body.markdown = plain_highlighted(&body.text, q);
    }
    for (i, a) in msg.attachments().enumerate() {
        let name = a
            .attachment_name()
            .map(|n| n.rsplit(['/', '\\']).next().unwrap_or(n).to_owned()) // name comes from the mail
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| format!("attachment-{}", i + 1));
        body.attachments.push((name, a.decoded().into_owned()));
    }
    body
}

/// Inline images (`src="cid:…"`) become data: URIs, so the HTML shows them on its own in a browser.
fn inline_cids(html: &str, msg: &mail_parser::Message) -> String {
    use base64::Engine;
    let mut out = html.to_owned();
    for p in msg.parts() {
        let Some(id) = p.content_id() else { continue };
        let cid = format!("cid:{}", id.trim_matches(['<', '>']));
        if !out.contains(&cid) {
            continue;
        }
        let mime = p.content_type().map_or("application/octet-stream".into(), |c| match c.subtype() {
            Some(sub) => format!("{}/{sub}", c.ctype()),
            None => c.ctype().to_owned(),
        });
        let data = base64::engine::general_purpose::STANDARD.encode(p.decoded());
        out = out.replace(&cid, &format!("data:{mime};base64,{data}"));
    }
    out
}

// ---------- HTML → StyledText markdown ----------

/// Escape so the text is taken literally: every ASCII punctuation character, leading
/// spaces kept as no-break spaces (no code blocks), Slint's placeholder dropped.
fn escape(s: &str, line_start: bool) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    let mut leading = line_start;
    for c in s.chars() {
        if leading && c == ' ' {
            out.push('\u{a0}');
            continue;
        }
        leading = false;
        match c {
            '\u{e541}' | '\r' => {}
            c if c.is_ascii_punctuation() => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out
}

/// `escape`, with the matches of the folded query `q` underlined in colour (StyledText has no background).
fn highlight(s: &str, line_start: bool, q: &str) -> String {
    let mut out = String::new();
    let mut at = 0;
    for r in find_folded(s, q) {
        out.push_str(&escape(&s[at..r.start], line_start && at == 0));
        out.push_str("<u><font color=\"#ff6d00\">");
        out.push_str(&escape(&s[r.clone()], line_start && r.start == 0));
        out.push_str("</font></u>");
        at = r.end;
    }
    out.push_str(&escape(&s[at..], line_start && at == 0));
    out
}

/// One line (a sender, a subject) as markdown, only when it has something to highlight.
pub fn highlight_line(s: &str, q: &str) -> Option<String> {
    (!find_folded(s, q).is_empty()).then(|| highlight(s, false, q))
}

/// Plain text as markdown, only when it has something to highlight.
fn plain_highlighted(text: &str, q: &str) -> Option<String> {
    if find_folded(text, q).is_empty() {
        return None;
    }
    let lines = text.lines().map(|l| if l.trim().is_empty() { "\u{a0}".into() } else { highlight(l, true, q) });
    Some(lines.collect::<Vec<_>>().join("\n"))
}

fn url_escape(u: &str) -> String {
    u.chars()
        .map(|c| match c {
            ' ' => "%20".into(),
            '(' => "%28".into(),
            ')' => "%29".into(),
            '<' => "%3C".into(),
            '>' => "%3E".into(),
            '\u{e541}' => String::new(),
            c if c.is_whitespace() => String::new(),
            c => c.to_string(),
        })
        .collect()
}

pub fn html_to_markdown(html: &str, q: &str) -> String {
    use html2text::render::RichAnnotation as A;
    let lines = match html2text::config::rich()
        .raw_mode(true) // layout tables become plain flowing text
        .lines_from_read(html.as_bytes(), 1000)
    {
        Ok(l) => l,
        Err(_) => return highlight(html, true, q),
    };
    let mut md = String::new();
    let mut blank = true; // no empty lines at the top
    for line in lines {
        let mut parts: Vec<_> = line.tagged_strings().cloned().collect();
        // html2text marks block structure with text prefixes: "# " headings, "> " quotes, "* " bullets.
        let (mut heading, mut quote, mut prefix) = (false, 0, "");
        if let Some(ts) = parts.first_mut().filter(|t| !t.tag.iter().any(|a| matches!(a, A::Preformat(_)))) {
            let mut s = ts.s.as_str();
            while let Some(rest) = s.strip_prefix("> ").or_else(|| (s == ">").then_some("")) {
                quote += 1;
                s = rest;
            }
            // ponytail: a paragraph that itself starts with "# " also shows as a heading
            let hashes = s.len() - s.trim_start_matches('#').len();
            if hashes > 0 && s[hashes..].starts_with(' ') {
                heading = true;
                s = &s[hashes + 1..];
            } else if let Some(rest) = s.strip_prefix("* ") {
                prefix = "•\u{a0}";
                s = rest;
            }
            ts.s = s.to_owned();
        }
        let mut out = String::new();
        for ts in &parts {
            let first = out.is_empty();
            let core = ts.s.trim();
            if core.is_empty() {
                out.push_str(&escape(&ts.s, first));
                continue;
            }
            let lead = &ts.s[..ts.s.len() - ts.s.trim_start().len()];
            let trail = &ts.s[ts.s.trim_end().len()..];
            let mut piece = highlight(core, false, q);
            let has = |f: fn(&A) -> bool| ts.tag.iter().any(f);
            if has(|a| matches!(a, A::Strikeout)) {
                piece = format!("~~{piece}~~");
            }
            if has(|a| matches!(a, A::Emphasis)) {
                piece = format!("*{piece}*");
            }
            if has(|a| matches!(a, A::Strong)) && !heading {
                piece = format!("**{piece}**");
            }
            if let Some(A::Link(url)) = ts.tag.iter().find(|a| matches!(a, A::Link(_))) {
                let url = url_escape(url);
                if !url.is_empty() && !url.starts_with('#') {
                    piece = format!("[{piece}]({url})");
                }
            }
            out.push_str(&escape(lead, first));
            out.push_str(&piece);
            out.push_str(&escape(trail, false));
        }
        if out.trim().is_empty() {
            // One empty line keeps a paragraph gap visible; more are only layout spacers.
            if !blank && quote == 0 {
                md.push_str("\u{a0}\n");
            }
            blank = true;
            continue;
        }
        blank = false;
        if heading {
            out = format!("**{out}**");
        }
        out = format!("{prefix}{out}");
        if quote > 0 {
            out = format!("{}<font color=\"#808080\">{out}</font>", "│\u{a0}".repeat(quote));
        }
        md.push_str(&out);
        md.push('\n');
    }
    md
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mbox(parts: &[&[u8]]) -> Vec<u8> {
        parts.concat()
    }

    #[test]
    fn split_and_headers() {
        let data = mbox(&[
            b"From 1@xxx Mon Jan 1 00:00:00 2024\n",
            b"From: =?utf-8?b?zpHOvc+Ezr/Pgc6vzrHPgg==?= <a@x.gr>\n",
            b"Subject: =?iso-8859-7?q?=C3=E5=E9=DC?=\n",
            b"Date: Mon, 1 Jan 2024 10:00:00 +0200\n",
            b"X-Gmail-Labels: =?UTF-8?B?zpHPgc+HzrXOuc6/zrjOtc+EzrfOvM6tzr0=?=\n =?UTF-8?B?zrEszpHPgM61z4PPhM6xzrvOvM6tzr3OsQ==?=\n",
            b"\nHello\nFrom here on, not a separator\n\n",
            b"From 2@xxx Tue Jan 2 00:00:00 2024\n",
            b"Subject: second\n\nbody\n",
        ]);
        let spans = split(&data, |_, _| {});
        assert_eq!(spans.len(), 2);
        // Blocks of any size, separators across their edges included, find the same messages.
        for block in 1..40 {
            assert_eq!(split_map(&data, block, |s, e| (s, e), |_, _| {}), spans, "block {block}");
        }
        let e = entry(&data, spans[0].0, spans[0].1);
        assert_eq!(e.from, "Αντορίας <a@x.gr>");
        assert_eq!(e.subject, "Γειά");
        assert_eq!(e.date, "01/01/2024 10:00");
        assert_eq!(e.labels, "Αρχειοθετημένα,Απεσταλμένα");
        assert!(e.sent);
        assert!(read(&data, &e, "").text.contains("not a separator"));
        assert_eq!(entry(&data, spans[1].0, spans[1].1).subject, "second");
    }

    #[test]
    fn greek_1253() {
        let (head, _, _) = WINDOWS_1253.encode("Subject: Καλημέρα σας\nFrom: Τέλης <t@x.gr>\n");
        let (body, _, _) = WINDOWS_1253.encode("<p>Άλλο <b>ένα</b> μήνυμα</p>\n");
        let data = mbox(&[
            b"From x Mon Jan 1 00:00:00 2024\n",
            &head,
            b"Content-Type: text/html; charset=iso-8859-1\n\n",
            &body,
        ]);
        let (s, e) = split(&data, |_, _| {})[0];
        let en = entry(&data, s, e);
        assert_eq!(en.subject, "Καλημέρα σας");
        assert_eq!(en.from, "Τέλης <t@x.gr>");
        let md = read(&data, &en, "").markdown.unwrap();
        assert!(md.contains("Άλλο **ένα** μήνυμα"), "{md}");
        assert!(search_text(&data, &en).contains("αλλο ενα μηνυμα"));
        assert!(en.search.contains("καλημερα σασ"));
        assert_eq!(fold("Άλλος Φίλος ΑΪΔΟΝΙ ΐ"), "αλλοσ φιλοσ αιδονι ι");
        assert_eq!(fold("φι\u{301}λος"), "φιλοσ");
        assert_eq!(fix_greek("Hôtel café"), "Hôtel café");
        assert_eq!(fix_greek("Î“ÎµÎ¹Î¬"), "Γειά"); // UTF-8 read as 1252
    }

    /// Opening time by phase, as the app does it (mmap):
    /// `RMAIL_MBOX=path cargo test --release bench -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench() {
        let path = std::env::var("RMAIL_MBOX").expect("RMAIL_MBOX");
        let file = std::fs::File::open(&path).unwrap();
        let data = unsafe { memmap2::Mmap::map(&file) }.unwrap();
        let t = std::time::Instant::now();
        let n = split(&data, |_, _| {}).len();
        println!("split {n} messages {:?}", t.elapsed());
        let t = std::time::Instant::now();
        let entries = index(&data, |_, _| {});
        println!("index {:?}", t.elapsed());
        let t = std::time::Instant::now();
        let chars: usize = std::thread::scope(|s| {
            let parts: Vec<_> =
                entries.chunks(entries.len().div_ceil(16)).map(|p| s.spawn(|| p.iter().map(|e| search_text(&data, e).len()).sum::<usize>())).collect();
            parts.into_iter().map(|h| h.join().unwrap()).sum()
        });
        println!("search_text on 16 threads {:?}, {} MB of text", t.elapsed(), chars >> 20);
        let mbox = std::path::Path::new(&path);
        let texts = par_map(&entries, |e| search_text(&data, e), |_, _| {});
        crate::cache::save_entries(mbox, &entries);
        crate::cache::save_texts(mbox, &texts);
        let t = std::time::Instant::now();
        let back = crate::cache::load_entries(mbox).unwrap();
        println!("cached list {:?}", t.elapsed());
        let t = std::time::Instant::now();
        crate::cache::load_texts(mbox, back.len()).unwrap();
        println!("cached search text {:?}", t.elapsed());
    }

    /// `RMAIL_MBOX=path cargo test --release -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_mailbox() {
        let path = std::env::var("RMAIL_MBOX").expect("RMAIL_MBOX");
        let data = std::fs::read(path).unwrap();
        let t = std::time::Instant::now();
        let entries = index(&data, |_, _| {});
        println!("messages {} sent {} index {:?}", entries.len(), entries.iter().filter(|e| e.sent).count(), t.elapsed());
        let broken = |s: &str| s.contains('\u{fffd}') || fix_greek(s) != s;
        let bad_headers: Vec<_> = entries.iter().filter(|e| broken(&e.subject) || broken(&e.from)).map(|e| &e.subject).collect();
        println!("broken headers {} {:?}", bad_headers.len(), &bad_headers[..bad_headers.len().min(5)]);
        let t = std::time::Instant::now();
        let (mut html, mut md_err, mut bad_body) = (0, 0, 0);
        for e in &entries {
            let b = read(&data, e, &fold(&std::env::var("RMAIL_Q").unwrap_or_default())); // RMAIL_Q: also check highlighting
            if let Some(md) = &b.markdown {
                html += 1;
                if let Err(err) = slint::StyledText::from_markdown(md) {
                    if md_err < 3 {
                        println!("markdown error in {:?}: {err}", e.subject);
                    }
                    md_err += 1;
                }
            }
            bad_body += broken(&b.text) as usize;
        }
        println!("read all {:?} html {html} markdown errors {md_err} broken bodies {bad_body}", t.elapsed());
    }

    #[test]
    fn markdown_is_literal_and_parses() {
        let md = html_to_markdown(
            "<h1># Title</h1><p>1. not a list &lt;b&gt; * x</p><a href='https://e.com/a b(c)'>link</a><table><tr><td>a</td><td>b</td></tr></table>", "",
        );
        assert!(md.contains("**\\# Title**"), "{md}");
        assert!(md.contains("[link](https://e.com/a%20b%28c%29)"), "{md}");
        assert!(slint::StyledText::from_markdown(&md).is_ok(), "{md}");
    }

    #[test]
    fn markdown_structure() {
        let md = html_to_markdown(
            "<p></p><p></p><h2>Head</h2><p>a</p><p></p><p></p><p></p><p>b</p><ul><li>one</li></ul><blockquote>q <b>x</b></blockquote>", "",
        );
        assert!(md.starts_with("**Head**\n"), "{md}");
        assert!(md.contains("a\n\u{a0}\nb\n"), "{md}"); // runs of empty lines collapse to one
        assert!(md.contains("•\u{a0}one"), "{md}");
        assert!(md.contains("│\u{a0}<font color=\"#808080\">q **x**</font>"), "{md}");
        assert!(slint::StyledText::from_markdown(&md).is_ok(), "{md}");
    }

    #[test]
    fn search_highlight() {
        let s = "Ο Φίλος μου, ΦΙΛΟΣ!";
        let found: Vec<_> = find_folded(s, "φιλοσ").into_iter().map(|r| &s[r]).collect();
        assert_eq!(found, ["Φίλος", "ΦΙΛΟΣ"]);
        let hl = "<u><font color=\"#ff6d00\">";
        let md = html_to_markdown("<p>Άλλο <b>ένα</b> φίλος</p><blockquote>ο φίλος</blockquote>", "φιλοσ");
        assert!(md.contains(&format!("{hl}φίλος</font></u>")), "{md}");
        assert!(slint::StyledText::from_markdown(&md).is_ok(), "{md}");
        let md = plain_highlighted("a-b\n\n  ΦΙΛΟΣ.", "φιλοσ").unwrap();
        assert_eq!(md, format!("a\\-b\n\u{a0}\n\u{a0}\u{a0}{hl}ΦΙΛΟΣ</font></u>\\."));
        assert!(slint::StyledText::from_markdown(&md).is_ok(), "{md}");
        assert!(plain_highlighted("nothing", "φιλοσ").is_none());
    }

    #[test]
    fn cid_images_inline() {
        let data = mbox(&[
            b"From x Mon Jan 1 00:00:00 2024\nSubject: s\nContent-Type: multipart/related; boundary=B\n\n",
            b"--B\nContent-Type: text/html\n\n<img src=\"cid:logo@x\">\n",
            b"--B\nContent-Type: image/png\nContent-ID: <logo@x>\nContent-Transfer-Encoding: base64\n\naGk=\n--B--\n",
        ]);
        let (s, e) = split(&data, |_, _| {})[0];
        let html = read(&data, &entry(&data, s, e), "").text;
        assert!(html.contains("src=\"data:image/png;base64,aGk=\""), "{html}");
    }
}
