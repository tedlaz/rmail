//! The list and the search text of an .mbox kept on disk, so the same file opens again without
//! being read through. Valid only while the .mbox has the same size and modification time; any
//! problem with a cache file just means it is built again. Only the most recently opened
//! mailboxes keep theirs.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::mail::{Entry, fold};

const MAGIC: &[u8; 8] = b"rmail\x01\x00\x00";
const KEEP: usize = 5; // mailboxes whose caches are kept

/// Removes the caches of all but the `KEEP` mailboxes used last (a cache's time is its last use).
fn prune(dir: &Path) {
    let Ok(list) = std::fs::read_dir(dir) else { return };
    let mut last_use: std::collections::HashMap<String, (SystemTime, Vec<PathBuf>)> = Default::default();
    for f in list.flatten() {
        let path = f.path();
        let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else { continue };
        let time = f.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
        let slot = last_use.entry(stem).or_insert((SystemTime::UNIX_EPOCH, Vec::new()));
        slot.0 = slot.0.max(time);
        slot.1.push(path);
    }
    let mut by_use: Vec<_> = last_use.into_values().collect();
    by_use.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
    for (_, files) in by_use.into_iter().skip(KEEP) {
        files.iter().for_each(|f| _ = std::fs::remove_file(f));
    }
}

/// The cache file `ext` of the mbox at `path`, with the mbox's size and time that make it valid.
fn file(path: &Path, ext: &str) -> Option<(PathBuf, [u64; 2])> {
    use std::hash::{Hash, Hasher};
    let meta = std::fs::metadata(path).ok()?;
    let time = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos() as u64;
    let mut h = std::hash::DefaultHasher::new();
    path.hash(&mut h);
    Some((dir()?.join(format!("{:016x}.{ext}", h.finish())), [meta.len(), time]))
}

fn dir() -> Option<PathBuf> {
    // tests keep away from the user's own caches
    if cfg!(test) { Some(std::env::temp_dir().join("rmail-cache-test")) } else { crate::config_file("cache") }
}

/// Bytes the caches take on disk.
pub fn size() -> u64 {
    let Some(Ok(list)) = dir().map(std::fs::read_dir) else { return 0 };
    list.flatten().filter_map(|f| f.metadata().ok()).map(|m| m.len()).sum()
}

/// Removes every cache; the open mailbox keeps its index in memory, and the next opening builds it again.
pub fn clear() {
    if let Some(Ok(list)) = dir().map(std::fs::read_dir) {
        list.flatten().for_each(|f| _ = std::fs::remove_file(f.path()));
    }
}

/// The saved indexes, last used first: each mbox's path (None if not noted) and its index files with their sizes.
pub fn list() -> Vec<(Option<String>, Vec<(PathBuf, u64)>)> {
    let Some(Ok(files)) = dir().map(std::fs::read_dir) else { return Vec::new() };
    let mut by_stem: std::collections::BTreeMap<String, (SystemTime, Option<String>, Vec<(PathBuf, u64)>)> = Default::default();
    for f in files.flatten() {
        let path = f.path();
        let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else { continue };
        let Ok(meta) = f.metadata() else { continue };
        let slot = by_stem.entry(stem).or_insert((SystemTime::UNIX_EPOCH, None, Vec::new()));
        slot.0 = slot.0.max(meta.modified().unwrap_or(SystemTime::UNIX_EPOCH));
        if path.extension().is_some_and(|e| e == "path") {
            slot.1 = std::fs::read_to_string(&path).ok();
        } else {
            slot.2.push((path, meta.len()));
        }
    }
    let mut out: Vec<_> = by_stem.into_values().filter(|s| !s.2.is_empty()).collect();
    out.sort_by(|a, b| b.0.cmp(&a.0));
    out.into_iter().map(|(_, mbox, files)| (mbox, files)).collect()
}

/// Notes which mbox a cache belongs to (cache file names are hashes), for `list`; also a use.
fn note_path(mbox: &Path, cache: &Path) {
    let _ = std::fs::write(cache.with_extension("path"), mbox.to_string_lossy().as_bytes());
}

fn write(path: &Path, ext: &str, body: &[u8]) {
    let Some((file, key)) = file(path, ext) else { return };
    let mut out = Vec::with_capacity(body.len() + 24);
    out.extend_from_slice(MAGIC);
    key.iter().for_each(|k| out.extend_from_slice(&k.to_le_bytes()));
    out.extend_from_slice(body);
    let _ = file.parent().map(std::fs::create_dir_all);
    let tmp = file.with_extension("tmp");
    // written whole, then renamed: a crash never leaves a half file under the real name
    if std::fs::write(&tmp, out).is_ok() {
        let _ = std::fs::rename(tmp, &file);
        note_path(path, &file);
    }
    if let Some(dir) = file.parent() {
        prune(dir);
    }
}

fn read(path: &Path, ext: &str) -> Option<Vec<u8>> {
    let (file, key) = file(path, ext)?;
    let mut data = std::fs::read(&file).ok()?;
    // a use: what `prune` keeps by
    let _ = std::fs::File::options().write(true).open(&file).and_then(|f| f.set_modified(SystemTime::now()));
    let mut head = Reader(&data[..]);
    if head.take(8)? != MAGIC || head.u64()? != key[0] || head.u64()? != key[1] {
        return None;
    }
    note_path(path, &file); // also covers caches made before `.path` files existed
    data.drain(..24);
    Some(data)
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn string(&mut self) -> Option<String> {
        let n = u32::from_le_bytes(self.take(4)?.try_into().ok()?) as usize;
        String::from_utf8(self.take(n)?.to_vec()).ok()
    }
}

fn push_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn encode_entries(entries: &[Entry]) -> Vec<u8> {
    let mut out = (entries.len() as u64).to_le_bytes().to_vec();
    for e in entries {
        for n in [e.start as u64, e.end as u64, e.timestamp as u64, e.sent as u64] {
            out.extend_from_slice(&n.to_le_bytes());
        }
        for s in [&e.from, &e.to, &e.subject, &e.labels, &e.date] {
            push_str(&mut out, s);
        }
    }
    out
}

fn decode_entries(data: &[u8]) -> Option<Vec<Entry>> {
    let mut r = Reader(data);
    let n = r.u64()? as usize;
    let mut out = Vec::with_capacity(n.min(data.len() / 72));
    for _ in 0..n {
        let (start, end, timestamp, sent) = (r.u64()? as usize, r.u64()? as usize, r.u64()? as i64, r.u64()? != 0);
        let (from, to, subject, labels, date) = (r.string()?, r.string()?, r.string()?, r.string()?, r.string()?);
        let search = fold(&format!("{from} {to} {subject} {labels}"));
        out.push(Entry { start, end, from, to, subject, labels, date, timestamp, sent, search });
    }
    r.0.is_empty().then_some(out)
}

fn encode_texts(texts: &[String]) -> Vec<u8> {
    let mut out = (texts.len() as u64).to_le_bytes().to_vec();
    texts.iter().for_each(|t| push_str(&mut out, t));
    out
}

fn decode_texts(data: &[u8]) -> Option<Vec<String>> {
    let mut r = Reader(data);
    let n = r.u64()? as usize;
    let out = (0..n).map(|_| r.string()).collect::<Option<Vec<_>>>()?;
    r.0.is_empty().then_some(out)
}

pub fn load_entries(mbox: &Path) -> Option<Vec<Entry>> {
    decode_entries(&read(mbox, "idx")?)
}

pub fn save_entries(mbox: &Path, entries: &[Entry]) {
    write(mbox, "idx", &encode_entries(entries));
}

/// The search texts, if cached for exactly these `n` messages.
pub fn load_texts(mbox: &Path, n: usize) -> Option<Vec<String>> {
    decode_texts(&read(mbox, "txt")?).filter(|t| t.len() == n)
}

pub fn save_texts(mbox: &Path, texts: &[String]) {
    write(mbox, "txt", &encode_texts(texts));
}

#[test]
fn prune_keeps_last_used() {
    let dir = std::env::temp_dir().join("rmail-prune-test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let day = std::time::Duration::from_secs(86400);
    for i in 0..7u32 {
        for ext in ["idx", "txt"] {
            let f = std::fs::File::create(dir.join(format!("{i}.{ext}"))).unwrap();
            // mailbox 0 used last, 6 first; for each, its newest file counts
            let age = day * (i * 2 + (ext == "idx") as u32);
            f.set_modified(SystemTime::now() - age).unwrap();
        }
    }
    prune(&dir);
    let mut left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
    left.sort();
    assert_eq!(left, ["0.idx", "0.txt", "1.idx", "1.txt", "2.idx", "2.txt", "3.idx", "3.txt", "4.idx", "4.txt"]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn round_trip() {
    let data = b"From x Mon Jan 1 00:00:00 2024\nFrom: \xce\x91 <a@x.gr>\nSubject: \xce\x93\xce\xb5\xce\xb9\xce\xac\nX-Gmail-Labels: Sent\n\nbody\n";
    let entries = crate::mail::index(data, |_, _| {});
    let back = decode_entries(&encode_entries(&entries)).unwrap();
    assert_eq!(format!("{entries:?}"), format!("{back:?}"));
    let bytes = encode_entries(&entries);
    assert!(decode_entries(&bytes[..bytes.len() - 1]).is_none()); // cut short: rebuilt, never wrong
    let texts = vec!["ένα".to_owned(), String::new()];
    assert_eq!(decode_texts(&encode_texts(&texts)).unwrap(), texts);

    let mbox = std::env::temp_dir().join("rmail-cache-test.mbox");
    std::fs::write(&mbox, data).unwrap();
    save_entries(&mbox, &entries);
    assert_eq!(load_entries(&mbox).map(|e| e.len()), Some(1));
    let idx = file(&mbox, "idx").unwrap().0;
    assert!(list().iter().any(|(m, f)| m.as_deref() == Some(&*mbox.to_string_lossy()) && f.iter().any(|(p, _)| *p == idx)));
    std::fs::write(&mbox, [&data[..], b"more"].concat()).unwrap(); // the mbox changed
    assert!(load_entries(&mbox).is_none());
    let _ = std::fs::remove_file(file(&mbox, "idx").unwrap().0);
    let _ = std::fs::remove_file(file(&mbox, "path").unwrap().0);
    let _ = std::fs::remove_file(mbox);
}
