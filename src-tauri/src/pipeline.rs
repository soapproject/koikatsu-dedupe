//! The unattended card intake, one command per step:
//!   convert  Sunshine cards -> KK cards, via the external CharaCardConv exe
//!   import   move KK cards into the collection, never overwriting
//!   auto     scan, pick one keeper per duplicate group, delete the rest
//! Every step is a dry run until `apply`, and a step that cannot prove a file
//! is safe to remove leaves it in place and reports it.

use crate::card::{read_card, CardError, CardMeta, CardType, Game};
use crate::core::{self, FileEntry, Progress};
use serde::Serialize;
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const CONVERTER: &str = "CharaCardConv_KKStoKK.exe";
/// What the converter prepends to the name it writes beside the original.
const CONVERTED_PREFIX: &str = "KKconv_";
/// The converter is a GUI program: on a bad card it can sit in an error dialog.
const CONVERT_TIMEOUT: Duration = Duration::from_secs(60);
const CONVERT_JOBS: usize = 4;

#[derive(Debug, Serialize)]
pub struct Note {
    pub path: PathBuf,
    pub reason: String,
}

fn note(path: &Path, reason: impl Into<String>) -> Note {
    Note { path: path.to_path_buf(), reason: reason.into() }
}

#[derive(Debug, Serialize)]
pub struct Move {
    pub from: PathBuf,
    pub to: PathBuf,
    pub renamed: bool,
}

// ---------- shared file handling ----------

/// Top-level pngs, sorted. Any listing failure is an error: a partial list
/// would silently leave cards behind.
fn top_pngs(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let fail = |e: io::Error| format!("{}: could not be listed ({e})", dir.display());
    let mut out = Vec::new();
    for e in fs::read_dir(dir).map_err(fail)? {
        let e = e.map_err(fail)?;
        let p = e.path();
        let png = p.extension().is_some_and(|x| x.eq_ignore_ascii_case("png"));
        if png && e.file_type().map_err(fail)?.is_file() {
            out.push(p);
        }
    }
    out.sort();
    Ok(out)
}

/// Names in use in a destination. Listed once, because the collection holds a
/// six-figure number of files on a network share. Folded, because Windows
/// treats `A.png` and `a.png` as one file.
struct Names {
    dir: PathBuf,
    used: HashSet<String>,
}

impl Names {
    fn of(dir: &Path) -> Result<Self, String> {
        let fail = |e: io::Error| format!("{}: could not be listed ({e})", dir.display());
        let mut used = HashSet::new();
        for e in fs::read_dir(dir).map_err(fail)? {
            used.insert(e.map_err(fail)?.file_name().to_string_lossy().to_lowercase());
        }
        Ok(Names { dir: dir.to_path_buf(), used })
    }

    /// Claims `name`, or `stem (2).ext`, `stem (3).ext`… when it is taken.
    fn claim(&mut self, from: &Path, name: &str) -> Move {
        let p = Path::new(name);
        let stem = p.file_stem().unwrap_or_default().to_string_lossy();
        let ext = p.extension().unwrap_or_default().to_string_lossy();
        let mut cand = name.to_string();
        let mut n = 2;
        while !self.used.insert(cand.to_lowercase()) {
            cand = format!("{stem} ({n}).{ext}");
            n += 1;
        }
        Move { from: from.to_path_buf(), to: self.dir.join(&cand), renamed: n > 2 }
    }
}

/// Move without ever overwriting, keeping the modified time (`auto` keeps the
/// newest card, so a reset time would change which one survives). Across
/// volumes: copy under a temporary non-png name, rename, and only then remove the
/// source. `fs::copy` is the native Windows copy: it keeps the time and runs at
/// full network speed, where a flushed or read-back copy was 5x slower on a NAS.
fn move_file(from: &Path, to: &Path) -> Result<(), String> {
    let err = |what: &str, e: io::Error| format!("{} -> {}: {what} ({e})", from.display(), to.display());
    let taken = || format!("{} -> {}: the destination already exists; nothing was moved", from.display(), to.display());
    if to.exists() {
        return Err(taken()); // fs::rename would replace it silently
    }
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    let mut part = to.as_os_str().to_owned();
    part.push(".kdedupe-part");
    let part = PathBuf::from(part);
    let copied = match fs::copy(from, &part).and_then(|n| Ok(n == fs::metadata(from)?.len())) {
        Ok(true) if to.exists() => Err(taken()),
        Ok(true) => fs::rename(&part, to).map_err(|e| err("rename failed", e)),
        Ok(false) => Err(format!("{} -> {}: the copy is incomplete", from.display(), to.display())),
        Err(e) => Err(err("copy failed", e)),
    };
    if copied.is_err() {
        let _ = fs::remove_file(&part);
        return copied;
    }
    core::remove_forced(from).map_err(|e| err("copied, but the source could not be removed", e))
}

// ---------- convert ----------

#[derive(Debug, Default, Serialize)]
pub struct Convert {
    pub candidates: Vec<PathBuf>,
    pub skipped: Vec<Note>,
}

pub fn plan_convert(root: &Path) -> Result<Convert, String> {
    let mut c = Convert::default();
    for f in top_pngs(root)? {
        match read_card(&f) {
            Ok(m) if m.game == Game::KoikatsuSunshine && m.card_type == CardType::Character => c.candidates.push(f),
            Ok(m) => c.skipped.push(note(&f, format!("not a Sunshine character card ({})", m.game.folder()))),
            Err(e) => c.skipped.push(note(&f, e.reason())),
        }
    }
    Ok(c)
}

/// The converter exits 0 even when it wrote nothing, so its output is what
/// counts: a whole KK card of the same character.
fn check_converted(original: &Path, converted: &Path) -> Result<(), String> {
    let bad = |why: String| format!("{}: {why}", converted.display());
    if !converted.is_file() {
        return Err(bad("the converter produced no such file".into()));
    }
    let before = read_card(original).map_err(|e| format!("{}: {}", original.display(), e.reason()))?;
    let after = read_card(converted).map_err(|e| bad(e.reason()))?;
    if after.game != Game::Koikatu || after.card_type != CardType::Character {
        return Err(bad("the output is not a KK character card".into()));
    }
    let who = |m: &CardMeta| (m.sex, m.lastname.clone(), m.firstname.clone());
    if who(&before) != who(&after) {
        return Err(bad("the output holds a different character".into()));
    }
    let len = fs::metadata(converted).map_err(|e| bad(e.to_string()))?.len();
    let end = after.blocks.iter().map(|b| after.base.saturating_add(b.pos).saturating_add(b.size)).max();
    if end.map_or(true, |e| e > len) {
        return Err(bad("the output is truncated".into()));
    }
    Ok(())
}

/// The converter writes its file at once but may leave its window open, so stop
/// it as soon as the output is good instead of waiting for it to exit.
fn run_converter(exe: &Path, root: &Path, name: &str, good: impl Fn() -> bool) -> Result<(), String> {
    let mut child = Command::new(exe)
        .arg(name)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{name}: could not start the converter ({e})"))?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return Ok(()), // judged by its output, not its exit code
            Ok(None) if good() => {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(());
            }
            Ok(None) if start.elapsed() < CONVERT_TIMEOUT => std::thread::sleep(Duration::from_millis(200)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{name}: the converter did not finish in {}s", CONVERT_TIMEOUT.as_secs()));
            }
            Err(e) => return Err(format!("{name}: {e}")),
        }
    }
}

#[derive(Debug, Default, Serialize)]
pub struct Converted {
    pub converted: Vec<Move>,
    pub errors: Vec<String>,
}

pub fn apply_convert(root: &Path, to: &Path, exe: &Path, cards: &[PathBuf], on: &(dyn Fn(Progress) + Sync)) -> Result<Converted, String> {
    fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    let mut names = Names::of(to)?;
    let output = |card: &Path| {
        let name = card.file_name().unwrap_or_default().to_string_lossy().to_string();
        (root.join(format!("{CONVERTED_PREFIX}{name}")), name)
    };
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let failed: Mutex<Vec<(usize, String)>> = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..CONVERT_JOBS.min(cards.len()) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(card) = cards.get(i) else { break };
                let (out, name) = output(card);
                // A good output left by all.bat or an interrupted run is used as is.
                if check_converted(card, &out).is_err() {
                    if let Err(e) = run_converter(exe, root, &name, || check_converted(card, &out).is_ok()) {
                        failed.lock().unwrap().push((i, e));
                    }
                }
                let d = done.fetch_add(1, Ordering::Relaxed) + 1;
                on(Progress { phase: "convert".into(), done: d as u64, total: cards.len() as u64 });
            });
        }
    });
    let failed = failed.into_inner().unwrap();
    let mut r = Converted::default();
    for (i, card) in cards.iter().enumerate() {
        if let Some((_, e)) = failed.iter().find(|(j, _)| *j == i) {
            r.errors.push(e.clone());
            continue;
        }
        let (out, name) = output(card);
        if let Err(e) = check_converted(card, &out) {
            r.errors.push(e);
            continue;
        }
        let mut m = names.claim(&out, &format!("{CONVERTED_PREFIX}{name}"));
        if let Err(e) = move_file(&out, &m.to) {
            r.errors.push(e);
            continue;
        }
        // Only now is the original redundant.
        if let Err(e) = core::discard(card) {
            r.errors.push(format!("{}: converted, but the original could not be removed ({e})", card.display()));
        }
        m.from = card.clone();
        r.converted.push(m);
    }
    Ok(r)
}

// ---------- import ----------

#[derive(Debug, Default, Serialize)]
pub struct Import {
    pub moves: Vec<Move>,
    pub skipped: Vec<Note>,
    pub bytes: u64,
}

/// Every KK card in `root` gets a free name in `to`, even when an identical
/// card is already there: removing duplicates is `auto`'s job. A Sunshine card
/// is held back, since it has not been converted yet.
pub fn plan_import(root: &Path, to: &Path) -> Result<Import, String> {
    let real = |p: &Path| fs::canonicalize(p).map_err(|e| format!("{}: {e}", p.display()));
    if real(root)? == real(to)? {
        return Err("--root and --to are the same folder".into());
    }
    let mut names = Names::of(to)?;
    let mut r = Import::default();
    for f in top_pngs(root)? {
        match read_card(&f) {
            Ok(m) if m.game == Game::Koikatu => {
                r.bytes += fs::metadata(&f).map(|m| m.len()).unwrap_or(0);
                let name = f.file_name().unwrap_or_default().to_string_lossy().to_string();
                r.moves.push(names.claim(&f, &name));
            }
            Ok(m) => r.skipped.push(note(&f, format!("not a KK card ({})", m.game.folder()))),
            Err(e) => r.skipped.push(note(&f, e.reason())),
        }
    }
    Ok(r)
}

#[derive(Debug, Default, Serialize)]
pub struct Imported {
    pub moved: usize,
    pub renamed: usize,
    pub errors: Vec<String>,
}

pub fn apply_import(plan: &Import, on: &dyn Fn(Progress)) -> Imported {
    let mut r = Imported::default();
    for (i, m) in plan.moves.iter().enumerate() {
        match move_file(&m.from, &m.to) {
            Ok(()) => {
                r.moved += 1;
                r.renamed += m.renamed as usize;
            }
            Err(e) => r.errors.push(e),
        }
        on(Progress { phase: "import".into(), done: i as u64 + 1, total: plan.moves.len() as u64 });
    }
    r
}

// ---------- auto ----------

/// The GUI's keep rules (dist/keep.js), by what they prefer.
#[derive(Debug, Clone)]
pub enum Keep {
    /// A name that matches.
    Match(regex_lite::Regex),
    Newest,
    Oldest,
    Largest,
    Smallest,
    Shortest,
    Longest,
}

pub fn parse_keep(s: &str) -> Result<Vec<Keep>, String> {
    s.split(',')
        .map(|r| match r.trim() {
            "newest" => Ok(Keep::Newest),
            "oldest" => Ok(Keep::Oldest),
            "largest" => Ok(Keep::Largest),
            "smallest" => Ok(Keep::Smallest),
            "shortest" => Ok(Keep::Shortest),
            "longest" => Ok(Keep::Longest),
            other => Err(format!(
                "unknown --keep rule {other:?} (newest, oldest, largest, smallest, shortest, longest)"
            )),
        })
        .collect()
}

/// The rules as the GUI saves them (`keep` in its `dedupe.cfg`):
/// `[{"type":"regex","pattern":"…"},{"type":"meta","key":"mtime","dir":"desc"}]`.
/// Unlike the GUI, a rule that cannot be used is an error: nobody is watching.
pub fn parse_keep_json(s: &str) -> Result<Vec<Keep>, String> {
    let v: serde_json::Value = serde_json::from_str(s).map_err(|e| e.to_string())?;
    let rules = v.as_array().filter(|a| !a.is_empty()).ok_or("expected a non-empty JSON array of rules")?;
    rules
        .iter()
        .map(|r| match (r["type"].as_str(), r["key"].as_str(), r["dir"].as_str()) {
            (Some("regex"), _, _) => {
                let p = r["pattern"].as_str().filter(|p| !p.is_empty()).ok_or("a regex rule has no pattern")?;
                regex_lite::Regex::new(p).map(Keep::Match).map_err(|e| format!("{p:?}: {e}"))
            }
            (_, Some("mtime"), Some("desc")) => Ok(Keep::Newest),
            (_, Some("mtime"), Some("asc")) => Ok(Keep::Oldest),
            (_, Some("size"), Some("desc")) => Ok(Keep::Largest),
            (_, Some("size"), Some("asc")) => Ok(Keep::Smallest),
            (_, Some("namelen"), Some("asc")) => Ok(Keep::Shortest),
            (_, Some("namelen"), Some("desc")) => Ok(Keep::Longest),
            _ => Err(format!("unknown keep rule {r}")),
        })
        .collect()
}

/// Same contract as pickKeeper in dist/keep.js: rules in order, first file on a full tie.
fn pick_keeper(files: &[FileEntry], rules: &[Keep]) -> usize {
    let key = |f: &FileEntry, r: &Keep| match r {
        Keep::Match(re) => !re.is_match(&f.name) as u8 as f64,
        Keep::Newest => -f.mtime,
        Keep::Oldest => f.mtime,
        Keep::Largest => -(f.size as f64),
        Keep::Smallest => f.size as f64,
        // UTF-16 units, as JavaScript's String.length counts them.
        Keep::Shortest => f.name.encode_utf16().count() as f64,
        Keep::Longest => -(f.name.encode_utf16().count() as f64),
    };
    let better = |a: &FileEntry, b: &FileEntry| {
        rules
            .iter()
            .map(|r| key(a, r).total_cmp(&key(b, r)))
            .find(|o| o.is_ne())
            .is_some_and(|o| o.is_lt())
    };
    let mut best = 0;
    for i in 1..files.len() {
        if better(&files[i], &files[best]) {
            best = i;
        }
    }
    best
}

#[derive(Debug, Serialize)]
pub struct Decision {
    pub keep: String,
    pub delete: Vec<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct Auto {
    pub plan: Vec<Decision>,
    pub bytes: u64,
    /// In a group, but left alone because the file on disk does not bear it out.
    pub held_back: Vec<Note>,
}

/// The index can be stale (a card replaced under the same name keeps its old
/// hash), and in char mode any two pngs with the same trailing bytes group
/// together. So every member is re-read before it may cost another its life.
fn verify(f: &FileEntry, mode: &str, hash: &str) -> Result<(), String> {
    let p = Path::new(&f.path);
    match core::live_hash(p, mode) {
        Some(h) if h == hash => {}
        Some(_) => return Err("changed since it was indexed (run scan --full)".into()),
        None => return Err("could not be read".into()),
    }
    if mode == "char" {
        match read_card(p) {
            Ok(_) => {}
            Err(CardError::Unrecognized(m)) if m.starts_with('【') => {}
            Err(e) => return Err(e.reason()),
        }
    }
    Ok(())
}

pub fn plan_auto(db: &Path, mode: &str, rules: &[Keep], on: &dyn Fn(Progress)) -> Auto {
    let mut a = Auto::default();
    let groups = core::list_groups(db, mode, usize::MAX);
    let total = groups.len() as u64;
    for (i, g) in groups.into_iter().enumerate() {
        let mut good = Vec::new();
        for f in g.files {
            match verify(&f, mode, &g.hash) {
                Ok(()) => good.push(f),
                Err(why) => a.held_back.push(note(Path::new(&f.path), why)),
            }
        }
        if good.len() > 1 {
            let keep = good.remove(pick_keeper(&good, rules));
            a.bytes += good.iter().map(|f| f.size).sum::<u64>();
            a.plan.push(Decision { keep: keep.path, delete: good.into_iter().map(|f| f.path).collect() });
        }
        on(Progress { phase: "verify".into(), done: i as u64 + 1, total });
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(name: &str, mtime: f64, size: u64) -> FileEntry {
        FileEntry { name: name.into(), path: name.into(), size, mtime }
    }

    /// Mirrors scripts/keep.test.mjs, so the CLI and GUI keep the same card.
    #[test]
    fn keeper_matches_the_gui_rules() {
        let k = |files: &[FileEntry], rules: &str| pick_keeper(files, &parse_keep(rules).unwrap());
        assert_eq!(k(&[f("x", 1., 0), f("y", 2., 0), f("z", 3., 0)], "newest"), 2);
        assert_eq!(k(&[f("a", 100., 0), f("b", 200., 0)], "oldest"), 0);
        assert_eq!(k(&[f("a", 0., 100), f("b", 0., 300)], "largest"), 1);
        assert_eq!(k(&[f("a", 0., 100), f("b", 0., 300)], "smallest"), 0);
        assert_eq!(k(&[f("img (2).png", 0., 0), f("img.png", 0., 0)], "shortest"), 1);
        assert_eq!(k(&[f("a", 5., 1), f("b", 5., 9)], "newest, largest"), 1, "a tie falls to the next rule");
        assert_eq!(k(&[f("a", 5., 1), f("b", 5., 1)], "newest"), 0, "a full tie keeps the first");
        let gui = r#"[{"type":"regex","label":"ver","pattern":"[vV](er)?[ ._]?\\d+([._]\\d+)*"},
            {"type":"regex","label":"pixiv","pattern":"^\\d+_p?\\d+\\.png$"},{"type":"meta","key":"mtime","dir":"desc"}]"#;
        let g = |files: &[FileEntry]| pick_keeper(files, &parse_keep_json(gui).unwrap());
        assert_eq!(g(&[f("126381922_5.png", 1., 0), f("KK_404059.png", 9., 0)]), 0, "pixiv over newer");
        assert_eq!(g(&[f("500_p1.png", 9., 0), f("z_v2.png", 1., 0)]), 1, "version over pixiv");
        assert_eq!(g(&[f("a.png", 1., 0), f("b.png", 2., 0)]), 1, "no match: newest");
        assert!(parse_keep_json(r#"[{"type":"regex","pattern":"("}]"#).is_err());
        assert!(parse_keep_json("[]").is_err());
        assert!(parse_keep("newst").is_err());
        assert!(parse_keep("").is_err());
    }

    #[test]
    fn a_taken_name_gets_a_suffix_regardless_of_case() {
        let mut n = Names { dir: PathBuf::from("d"), used: ["ç.png".to_string()].into() };
        let src = Path::new("s.png");
        assert_eq!(n.claim(src, "Ç.png").to, Path::new("d").join("Ç (2).png"));
        assert_eq!(n.claim(src, "ç.png").to, Path::new("d").join("ç (3).png"));
        assert!(!n.claim(src, "free.png").renamed);
    }

    /// `import` crosses volumes, which a test cannot arrange; the refusal to
    /// overwrite is what must hold on either path.
    #[test]
    fn move_file_never_overwrites_and_keeps_the_time() {
        let d = std::env::temp_dir().join("kdedupe_move_file");
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let (a, b, c) = (d.join("a.png"), d.join("b.png"), d.join("c.png"));
        fs::write(&a, b"new").unwrap();
        fs::write(&b, b"old").unwrap();
        assert!(move_file(&a, &b).is_err());
        assert_eq!(fs::read(&b).unwrap(), b"old");
        assert!(a.exists());
        let t = fs::metadata(&a).unwrap().modified().unwrap();
        move_file(&a, &c).unwrap();
        assert_eq!(fs::metadata(&c).unwrap().modified().unwrap(), t);
        assert!(!a.exists());
    }
}
