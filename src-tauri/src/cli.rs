//! Headless CLI sharing the GUI's dedup core, so an AI agent (or a human) can
//! drive scan / list / delete from a terminal and read JSON on stdout. Console
//! subsystem (no `windows_subsystem="windows"`), so stdout works in a shell.
//! ponytail: hand-rolled arg parse; switch to clap past ~a dozen subcommands.

// card/msgpack are `pub` in the GUI's lib crate, where unused items are part
// of a public API and not lint-worthy; here they're private to this binary
// crate, so items the CLI's own call graph never reaches (e.g. msgpack's
// cursor position getter) would otherwise warn as dead code. Silenced at the
// mod boundary rather than upstream, so the shared source files stay clean
// for the lib crate's own (correct) lint behavior. Being module-level, this
// also masks any NEW dead code later added to card.rs/msgpack.rs and reached
// only from the GUI side, not just the three items unused today — there is
// no narrower fix without editing those shared files, which is out of this
// task's scope.
#[path = "msgpack.rs"]
#[allow(dead_code)]
mod msgpack;
#[path = "card.rs"]
#[allow(dead_code)]
mod card;
#[path = "core.rs"]
mod core;
#[path = "organize.rs"]
mod organize;
#[path = "pipeline.rs"]
mod pipeline;

use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

// Flags that take no value (presence = true). Everything else is `--name value`.
const BOOL_FLAGS: &[&str] = &["full", "apply", "recursive"];

const USAGE: &str = "\
kdedupe — headless dedup CLI (same dedupe.sqlite as the GUI)

USAGE:
  kdedupe <command> [--flags] [NAMES...]

COMMANDS:
  scan   --root DIR [--db P] [--mode byte|char] [--full] [--recursive]  scan+hash; prints counts
  groups [--db P] [--mode byte|char] [--limit N]           list duplicate groups (JSON)
  stats  [--db P] [--mode byte|char]                       group/dup-file counts
  strings --path PNG                                       readable card strings (JSON)
  count  --root DIR [--recursive]                           number of pngs (subtree if --recursive)
  delete --root DIR [--db P] NAME...                        DRY-RUN; add --apply to delete
  organize --root DIR [--recursive] [--game-root DIR]      DRY-RUN; add --apply to move
  convert --root DIR --to DIR [--converter EXE]            DRY-RUN; Sunshine -> KK cards
  import --root DIR --to DIR                               DRY-RUN; move KK cards in, never overwriting
  auto   --root DIR --db P --mode byte|char [--recursive] [--keep RULES | --keep-rules FILE] [--limit N]
                                                           DRY-RUN; scan, keep one per group, delete the rest
  config                                                    show resolved root/db/mode (JSON)
  describe                                                  machine-readable manifest (JSON)
  --help | --version

--root/--db/--mode default to the GUI's last-used values (app_data_dir/config.json)
when the flag is omitted; run `config` to see what got resolved. `organize` is the
exception: it always needs an explicit --root, since --apply moves files.
Defaults if unset: --mode byte; --db = %APPDATA%/io.github.soapproject.koikatsu-dedupe/dedupe.sqlite
convert, import and auto are one step each of an unattended intake. They take no
defaults from the GUI; --apply carries them out.
--keep is a comma list tried in order (default newest): newest oldest largest
smallest shortest longest (the last two compare name length). `--keep gui` uses the
rules set in the GUI. --keep-rules reads a
JSON file in the GUI's own format, which also allows regex rules.
delete is dry-run by default; --apply sends files to the Recycle Bin (recoverable).
organize is dry-run by default too, but its --apply MOVES the cards into
[Game]/[Male|Female] under --root: no Recycle Bin, no undo. Read the dry-run's
moves list first, and check the root it echoes back is the tree you meant.";

fn parse(args: &[String]) -> (Vec<String>, HashMap<String, String>) {
    let mut pos = Vec::new();
    let mut flags = HashMap::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if let Some(name) = a.strip_prefix("--") {
            if BOOL_FLAGS.contains(&name) {
                flags.insert(name.to_string(), "1".into());
            } else if i + 1 < args.len() {
                flags.insert(name.to_string(), args[i + 1].clone());
                i += 1;
            } else {
                flags.insert(name.to_string(), String::new());
            }
        } else {
            pos.push(a.clone());
        }
        i += 1;
    }
    (pos, flags)
}

fn app_data_dir() -> PathBuf {
    // Mirror the GUI's app_data_dir so the CLI hits the same library by default.
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
    Path::new(&base).join("io.github.soapproject.koikatsu-dedupe")
}

fn default_db() -> PathBuf {
    app_data_dir().join("dedupe.sqlite")
}

/// The GUI mirrors its last-used {root, db, mode} here (see lib.rs `save_cfg`),
/// so the CLI can default to the same library the user is actually working on.
/// $KDEDUPE_CONFIG overrides the location (tests point it at a nonexistent file
/// to stay hermetic).
fn config_path() -> PathBuf {
    match std::env::var("KDEDUPE_CONFIG") {
        Ok(p) => PathBuf::from(p),
        Err(_) => app_data_dir().join("config.json"),
    }
}

/// Missing/garbage file -> empty object.
fn load_cfg() -> Value {
    std::fs::read_to_string(config_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}))
}

fn cfg_str(cfg: &Value, k: &str) -> Option<String> {
    cfg.get(k)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn out(v: Value) {
    println!("{}", serde_json::to_string_pretty(&v).unwrap());
}

fn describe(db: &Path) -> Value {
    json!({
        "tool": "kdedupe",
        "version": env!("CARGO_PKG_VERSION"),
        "summary": "Headless Koikatsu card deduplicator. Shares dedupe.sqlite with the GUI.",
        "default_db": db.to_string_lossy(),
        "config_fallback": "--root/--db/--mode default to app_data_dir/config.json (GUI's last-used); run `config` to inspect. EXCEPTION: `organize` never falls back — it requires an explicit --root, because --apply moves files and a forgotten --root would reorganize the GUI's last-used library",
        "modes": ["byte", "char"],
        "safe_workflow": ["scan", "groups", "(agent picks names to delete, keeping 1 per group)", "delete (dry-run)", "delete --apply"],
        "safe_workflow_organize": ["organize --root DIR (dry-run)", "(agent reviews moves/unrecognized/unreadable)", "organize --root DIR --apply"],
        "safe_workflow_intake": ["convert (dry-run, then --apply)", "import (dry-run, then --apply)", "auto (dry-run, then --apply)"],
        "organize_is_a_move": "organize --apply MOVES files into [Game]/[Male|Female] under --root. Unlike delete --apply there is no Recycle Bin step and no undo — only the dry-run stands between a wrong --root and a reorganized tree, so --root is always required and is echoed back in the output",
        "commands": [
            {"name":"scan","args":[{"name":"--root","required":true,"type":"dir"},{"name":"--db","type":"path"},{"name":"--mode","type":"byte|char","default":"byte"},{"name":"--full","type":"bool"},{"name":"--recursive","type":"bool"}],"output":"{total,groups,dup_files,new,pruned}"},
            {"name":"groups","args":[{"name":"--db","type":"path"},{"name":"--mode","type":"byte|char","default":"byte"},{"name":"--limit","type":"int"}],"output":"[{hash,files:[{name,path,size,mtime}]}]"},
            {"name":"stats","args":[{"name":"--db","type":"path"},{"name":"--mode","type":"byte|char","default":"byte"}],"output":"{groups,dup_files,synced}"},
            {"name":"strings","args":[{"name":"--path","required":true,"type":"png"}],"output":"[string]"},
            {"name":"count","args":[{"name":"--root","required":true,"type":"dir"},{"name":"--recursive","type":"bool"}],"output":"int"},
            {"name":"delete","args":[{"name":"--root","required":true,"type":"dir"},{"name":"--db","type":"path"},{"name":"NAME...","required":true,"type":"filename[]"},{"name":"--apply","type":"bool"}],"output":"dry-run: {dry_run,would_delete,count}; --apply: {deleted,freed,errors}"},
            {"name":"organize","args":[{"name":"--root","required":true,"type":"dir"},{"name":"--recursive","type":"bool"},{"name":"--game-root","type":"dir"},{"name":"--apply","type":"bool"}],"output":"dry-run: {dry_run,root,moves,skipped,unrecognized,unreadable,voice_incompatible,voice_source,voice_ok,hint}; --apply: {root,moved,already_filed,renamed,errors}. The dry-run buckets are not disjoint: with --game-root, an already-filed card is voice-checked too, so one that fails to parse appears in BOTH skipped and unreadable (or unrecognized). It is still only skipped — the extra entry reports the read failure, it does not add work"},
            {"name":"convert","args":[{"name":"--root","required":true,"type":"dir"},{"name":"--to","required":true,"type":"dir"},{"name":"--converter","type":"path","default":"<root>/CharaCardConv_KKStoKK.exe"},{"name":"--apply","type":"bool"}],"output":"dry-run: {dry_run,root,to,converter,candidates,skipped}; --apply: {root,to,converted:[{from,to,renamed}],skipped,errors}. An original goes to the Recycle Bin only once its KK card is checked and in --to; a failed card stays and is in errors"},
            {"name":"import","args":[{"name":"--root","required":true,"type":"dir"},{"name":"--to","required":true,"type":"dir, must exist"},{"name":"--apply","type":"bool"}],"output":"dry-run: {dry_run,root,to,moves:[{from,to,renamed}],count,renamed,bytes,skipped}; --apply: {root,to,moved,renamed,skipped,errors}. A taken name becomes 'name (2).png', even for identical cards; modified times are kept"},
            {"name":"auto","args":[{"name":"--root","required":true,"type":"dir"},{"name":"--db","required":true,"type":"path"},{"name":"--mode","required":true,"type":"byte|char"},{"name":"--recursive","type":"bool"},{"name":"--keep","type":"comma list of newest|oldest|largest|smallest|shortest|longest, or gui = the rules saved by the GUI","default":"newest"},{"name":"--keep-rules","type":"path, JSON array in the GUI's format: {type:regex,pattern} or {type:meta,key:mtime|size|namelen,dir:desc|asc}"},{"name":"--limit","type":"int, plan entries to print","default":50},{"name":"--apply","type":"bool"}],"output":"{dry_run,root,db,mode,scan:{total,new,pruned},groups,delete,bytes,held_back,plan:[{keep,delete}]}; --apply adds {deleted,freed,errors,groups_left}. Every card is re-read first; held_back lists group members left alone because the file no longer matches the index or is not a card"},
            {"name":"config","args":[],"output":"{config_file,saved,resolved:{root,db,mode}}"}
        ]
    })
}

/// Explicit, complete flags only: the intake commands move and delete files, so
/// a typo (which `parse` lets through) or a value inherited from the GUI must
/// not decide what they act on.
fn strict<'a, const N: usize>(
    cmd: &str,
    pos: &[String],
    flags: &'a HashMap<String, String>,
    required: [&str; N],
    optional: &[&str],
) -> Result<[&'a str; N], i32> {
    let known = |f: &str| f == "apply" || required.contains(&f) || optional.contains(&f);
    if let Some(bad) = flags.keys().find(|f| !known(f)) {
        eprintln!("error: {cmd} has no --{bad}");
        return Err(2);
    }
    if let Some(extra) = pos.get(1) {
        eprintln!("error: {cmd} takes no argument {extra:?}");
        return Err(2);
    }
    if let Some(k) = required.iter().chain(optional).find(|k| flags.get(**k).is_some_and(|v| v.is_empty())) {
        eprintln!("error: --{k} needs a value");
        return Err(2);
    }
    let mut out = [""; N];
    for (o, k) in out.iter_mut().zip(required) {
        *o = need(flags, k, cmd)?;
    }
    Ok(out)
}

fn fail(e: impl std::fmt::Display) -> i32 {
    eprintln!("error: {e}");
    1
}

/// Spell a scan root the way the GUI's folder dialog does. The index is keyed by
/// path text, so `z:/cards/` against rows stored as `Z:\cards\…` would prune
/// every one of them and re-read the whole library.
fn scan_root(p: &Path) -> PathBuf {
    let p = std::env::current_dir().map(|d| d.join(p)).unwrap_or_else(|_| p.to_path_buf());
    let mut s = p.to_string_lossy().to_string();
    if cfg!(windows) {
        s = s.replace('/', "\\");
        if s.as_bytes().get(1) == Some(&b':') {
            s[..1].make_ascii_uppercase();
        }
        while s.len() > 3 && s.ends_with('\\') {
            s.pop();
        }
    }
    PathBuf::from(s)
}

fn progress(p: core::Progress) {
    eprintln!("[{}] {}/{}", p.phase, p.done, p.total);
}

fn cmd_convert(pos: &[String], flags: &HashMap<String, String>) -> Result<i32, i32> {
    let [root, to] = strict("convert", pos, flags, ["root", "to"], &["converter"])?;
    // Absolute: the converter runs with --root as its working directory.
    let here = std::env::current_dir().map_err(fail)?;
    let (root, to) = (here.join(root), here.join(to));
    let exe = flags.get("converter").map_or_else(|| root.join(pipeline::CONVERTER), |c| here.join(c));
    if !exe.is_file() {
        return Err(fail(format!("converter not found: {}", exe.display())));
    }
    let plan = pipeline::plan_convert(&root).map_err(fail)?;
    if !flags.contains_key("apply") {
        out(json!({"dry_run":true,"root":root,"to":to,"converter":exe,"candidates":plan.candidates,"skipped":plan.skipped}));
        return Ok(0);
    }
    let r = pipeline::apply_convert(&root, &to, &exe, &plan.candidates, &progress).map_err(fail)?;
    out(json!({"root":root,"to":to,"converted":r.converted,"skipped":plan.skipped,"errors":r.errors}));
    Ok(!r.errors.is_empty() as i32)
}

fn cmd_import(pos: &[String], flags: &HashMap<String, String>) -> Result<i32, i32> {
    let [root, to] = strict("import", pos, flags, ["root", "to"], &[])?;
    let plan = pipeline::plan_import(Path::new(root), Path::new(to)).map_err(fail)?;
    if !flags.contains_key("apply") {
        let renamed = plan.moves.iter().filter(|m| m.renamed).count();
        out(json!({"dry_run":true,"root":root,"to":to,"moves":plan.moves,"count":plan.moves.len(),"renamed":renamed,"bytes":plan.bytes,"skipped":plan.skipped}));
        return Ok(0);
    }
    let r = pipeline::apply_import(&plan, &progress);
    out(json!({"root":root,"to":to,"moved":r.moved,"renamed":r.renamed,"skipped":plan.skipped,"errors":r.errors}));
    Ok(!r.errors.is_empty() as i32)
}

fn cmd_auto(pos: &[String], flags: &HashMap<String, String>) -> Result<i32, i32> {
    let [root, db, mode] = strict("auto", pos, flags, ["root", "db", "mode"], &["recursive", "keep", "keep-rules", "limit"])?;
    let usage = |e: String| {
        eprintln!("error: {e}");
        2
    };
    if mode != "byte" && mode != "char" {
        return Err(usage(format!("--mode must be byte or char, not {mode:?}")));
    }
    let keep = match (flags.get("keep"), flags.get("keep-rules")) {
        (Some(_), Some(_)) => return Err(usage("use --keep or --keep-rules, not both".into())),
        (_, Some(p)) => std::fs::read_to_string(p)
            .map_err(|e| e.to_string())
            .and_then(|s| pipeline::parse_keep_json(&s))
            .map_err(|e| usage(format!("--keep-rules {p}: {e}")))?,
        // Only on request: rules someone set in the GUI must not silently decide
        // what an unattended run deletes.
        (Some(k), None) if k == "gui" => match load_cfg().get("keep") {
            Some(k) => pipeline::parse_keep_json(&k.to_string()),
            None => Err("no keep rules saved there; open the GUI (v0.1.17 or later) once".into()),
        }
        .map_err(|e| usage(format!("--keep gui: {}: {e}", config_path().display())))?,
        (k, None) => pipeline::parse_keep(k.map_or("newest", |s| s)).map_err(usage)?,
    };
    let limit: usize = match flags.get("limit") {
        Some(s) => s.parse().map_err(|_| usage(format!("--limit must be a number, not {s:?}")))?,
        None => 50,
    };
    let (root, db) = (&scan_root(Path::new(root)), Path::new(db));
    let scan = core::sync(root, db, mode, false, flags.contains_key("recursive"), &mut progress).map_err(fail)?;
    let a = pipeline::plan_auto(db, mode, &keep, &progress);
    let names: Vec<String> = a.plan.iter().flat_map(|d| d.delete.iter().cloned()).collect();
    let mut v = json!({
        "dry_run": !flags.contains_key("apply"),
        "root": root, "db": db, "mode": mode,
        "scan": {"total": scan.total, "new": scan.new, "pruned": scan.pruned},
        "groups": a.plan.len(), "delete": names.len(), "bytes": a.bytes,
        "held_back": a.held_back,
        "plan": a.plan.iter().take(limit).collect::<Vec<_>>(),
    });
    if !flags.contains_key("apply") {
        out(v);
        return Ok(0);
    }
    let (deleted, freed, errors) = core::delete_files(root, db, &names);
    v["deleted"] = json!(deleted);
    v["freed"] = json!(freed);
    v["errors"] = json!(errors);
    v["groups_left"] = json!(core::list_groups(db, mode, usize::MAX).len());
    out(v);
    Ok(!errors.is_empty() as i32)
}

fn need<'a>(flags: &'a HashMap<String, String>, k: &str, cmd: &str) -> Result<&'a String, i32> {
    flags.get(k).ok_or_else(|| {
        eprintln!("error: {cmd} needs --{k}");
        2
    })
}

pub fn run(argv: &[String]) -> i32 {
    // help/version read as flags but behave like commands; handle before parsing
    // (the parser would otherwise swallow `--help`/`--version` as value-flags).
    if argv.is_empty() {
        eprintln!("{USAGE}");
        return 2;
    }
    if argv.iter().any(|a| a == "-h" || a == "--help" || a == "help") {
        println!("{USAGE}"); // explicit help -> stdout, exit 0
        return 0;
    }
    if argv.iter().any(|a| a == "-V" || a == "--version" || a == "version") {
        println!("kdedupe {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }

    let (pos, flags) = parse(argv);
    let cmd = pos.first().map(|s| s.as_str()).unwrap_or("");
    // Resolution order for db/root/mode: explicit flag -> GUI's saved config -> default.
    let cfg = load_cfg();
    let db = flags
        .get("db")
        .cloned()
        .or_else(|| cfg_str(&cfg, "db"))
        .map(PathBuf::from)
        .unwrap_or_else(default_db);
    let mode = flags
        .get("mode")
        .cloned()
        .or_else(|| cfg_str(&cfg, "mode"))
        .unwrap_or_else(|| "byte".into());
    // root has no static default; fall back to the GUI's saved root, else error.
    let need_root = |cmd: &str| -> Result<PathBuf, i32> {
        flags
            .get("root")
            .cloned()
            .or_else(|| cfg_str(&cfg, "root"))
            .map(PathBuf::from)
            .ok_or_else(|| {
                eprintln!("error: {cmd} needs --root (and no saved config root found)");
                2
            })
    };

    match cmd {
        "scan" => {
            let root = match need_root("scan") {
                Ok(r) => scan_root(&r),
                Err(c) => return c,
            };
            let full = flags.contains_key("full");
            let recursive = flags.contains_key("recursive");
            let mut on = |p: core::Progress| eprintln!("[{}] {}/{}", p.phase, p.done, p.total);
            match core::sync(&root, &db, &mode, full, recursive, &mut on) {
                Ok(r) => {
                    out(json!({"total":r.total,"groups":r.groups,"dup_files":r.dup_files,"new":r.new,"pruned":r.pruned}));
                    0
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    1
                }
            }
        }
        "groups" => {
            let limit = flags
                .get("limit")
                .and_then(|s| s.parse().ok())
                .unwrap_or(usize::MAX);
            out(serde_json::to_value(core::list_groups(&db, &mode, limit)).unwrap());
            0
        }
        "stats" => {
            let g = core::list_groups(&db, &mode, usize::MAX);
            let dup: usize = g.iter().map(|x| x.files.len()).sum();
            out(json!({"groups":g.len(),"dup_files":dup,"synced":core::mode_hashed(&db,&mode)}));
            0
        }
        "strings" => {
            let path = match need(&flags, "path", "strings") {
                Ok(p) => p,
                Err(c) => return c,
            };
            out(serde_json::to_value(core::card_strings(Path::new(path))).unwrap());
            0
        }
        "count" => {
            let root = match need_root("count") {
                Ok(r) => r,
                Err(c) => return c,
            };
            out(json!(core::count_pngs(&root, flags.contains_key("recursive"))));
            0
        }
        "delete" => {
            let root = match need_root("delete") {
                Ok(r) => r,
                Err(c) => return c,
            };
            let names: Vec<String> = pos[1..].to_vec();
            if names.is_empty() {
                eprintln!("error: delete needs at least one NAME");
                return 2;
            }
            if flags.contains_key("apply") {
                let (deleted, freed, errors) = core::delete_files(&root, &db, &names);
                out(json!({"deleted":deleted,"freed":freed,"errors":errors}));
                if errors.is_empty() {
                    0
                } else {
                    1
                }
            } else {
                out(json!({"dry_run":true,"would_delete":names,"count":names.len(),"hint":"re-run with --apply to delete (to Recycle Bin)"}));
                0
            }
        }
        "organize" => {
            // organize does NOT inherit the saved-config root fallback that
            // scan/count/delete use. scan and count are read-only, and delete
            // still needs explicit NAME arguments; organize is the first
            // MUTATING command whose only required argument would otherwise
            // have an implicit default, so a forgotten --root would bulk-move
            // whichever library the GUI last touched. Nothing is deleted, but
            // unwinding a six-figure card collection is hours of work.
            let root = match flags.get("root").filter(|s| !s.is_empty()) {
                Some(r) => PathBuf::from(r),
                None => {
                    eprintln!(
                        "error: organize needs an explicit --root DIR.\n\
                         Unlike scan/count/delete it deliberately does NOT fall back to the GUI's saved root:\n\
                         --apply MOVES files, so a forgotten --root would reorganize the last library the GUI used."
                    );
                    return 2;
                }
            };
            let recursive = flags.contains_key("recursive");
            let support = flags.get("game-root").map(|g| organize::voice_support(Path::new(g)));
            let p = organize::plan(&root, recursive, support.as_ref());
            if flags.contains_key("apply") {
                let r = organize::apply(&p);
                out(json!({
                    // Echo the tree actually operated on: a move is not
                    // undoable from here, so the target must be visible in
                    // the output, not merely implied by the arguments.
                    "root": root.to_string_lossy(),
                    "moved": r.moved,
                    "already_filed": r.already_filed,
                    "renamed": r.renamed,
                    "errors": r.errors,
                }));
                if r.errors.is_empty() {
                    0
                } else {
                    1
                }
            } else {
                out(json!({
                    "dry_run": true,
                    "root": root.to_string_lossy(),
                    "moves": p.moves,
                    "skipped": p.skipped,
                    "unrecognized": p.unrecognized,
                    "unreadable": p.unreadable,
                    "voice_incompatible": p.voice_incompatible,
                    "voice_source": support.as_ref().map(|s| s.source.clone()),
                    "voice_ok": support.as_ref().map(|s| s.ok),
                    "hint": "re-run with --apply to move the cards",
                }));
                0
            }
        }
        "convert" => cmd_convert(&pos, &flags).unwrap_or_else(|c| c),
        "import" => cmd_import(&pos, &flags).unwrap_or_else(|c| c),
        "auto" => cmd_auto(&pos, &flags).unwrap_or_else(|c| c),
        "config" => {
            // Show what the CLI resolved (and from where) so an agent can confirm
            // it's pointed at the user's actual library before scanning/deleting.
            out(json!({
                "config_file": config_path().to_string_lossy(),
                "saved": cfg,
                "resolved": { "root": cfg_str(&cfg, "root"), "db": db.to_string_lossy(), "mode": mode },
            }));
            0
        }
        "describe" => {
            out(describe(&db));
            0
        }
        "" => {
            eprintln!("error: no command (try --help)\n\n{USAGE}");
            2
        }
        other => {
            eprintln!("error: unknown command '{other}'\n\n{USAGE}");
            2
        }
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(run(&argv));
}
