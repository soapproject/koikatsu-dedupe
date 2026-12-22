//! convert / import / auto through the built `kdedupe` binary, on synthesised cards.

mod common;

use common::fixture::card;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};
use std::{env, fs};

const KK: &str = "【KoiKatuChara】";
const KKS: &str = "【KoiKatuCharaSun】";

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kdedupe"))
        .args(args)
        .env("KDEDUPE_CONFIG", "__kdedupe_no_such_config__.json")
        .output()
        .expect("run kdedupe")
}

#[test]
fn auto_uses_the_gui_rules_only_when_asked() {
    let (root, out) = dirs("auto_gui");
    let c = card(KK, 1, "Aoi", "Mori", Some(1));
    write_aged(&root.join("old_v2.png"), &c, 9);
    write_aged(&root.join("new.png"), &recover(&c, b"x"), 1);
    let (cfg, db) = (out.join("config.json"), out.join("i.sqlite"));
    let auto = |keep: &str| {
        Command::new(env!("CARGO_BIN_EXE_kdedupe"))
            .args(["auto", "--root", s(&root), "--db", s(&db), "--mode", "char", "--keep", keep])
            .env("KDEDUPE_CONFIG", &cfg)
            .output()
            .unwrap()
    };
    let deletes = |keep: &str, name: &str| {
        let v: Value = serde_json::from_slice(&auto(keep).stdout).unwrap();
        assert!(v["plan"][0]["delete"][0].as_str().unwrap().ends_with(name), "{keep}: {v}");
    };
    assert_eq!(auto("gui").status.code(), Some(2), "nothing saved: refuse, do not guess");
    fs::write(&cfg, r#"{"keep":[{"type":"regex","pattern":"_v\\d"},{"type":"meta","key":"mtime","dir":"desc"}]}"#).unwrap();
    deletes("gui", "new.png");
    deletes("newest", "old_v2.png");
}

fn json(code: i32, args: &[&str]) -> Value {
    let o = run(args);
    assert_eq!(o.status.code(), Some(code), "{args:?}\n{}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).expect("JSON on stdout")
}

fn dirs(test: &str) -> (PathBuf, PathBuf) {
    let t = env::temp_dir().join(format!("kdedupe_pipeline_{test}"));
    let _ = fs::remove_dir_all(&t);
    let (a, b) = (t.join("in"), t.join("out"));
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    (a, b)
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn len(v: &Value) -> usize {
    v.as_array().unwrap().len()
}

/// The same character behind a different cover: one extra PNG chunk before IEND.
fn recover(card: &[u8], cover: &[u8]) -> Vec<u8> {
    let mut v = card[..33].to_vec(); // signature + IHDR
    v.extend_from_slice(&(cover.len() as u32).to_be_bytes());
    v.extend_from_slice(b"tEXt");
    v.extend_from_slice(cover);
    v.extend_from_slice(&[0; 4]);
    v.extend_from_slice(&card[33..]);
    v
}

fn write_aged(p: &Path, bytes: &[u8], days_old: u64) {
    fs::write(p, bytes).unwrap();
    let t = SystemTime::now() - Duration::from_secs(days_old * 86_400);
    fs::File::options().write(true).open(p).unwrap().set_modified(t).unwrap();
}

#[test]
fn import_keeps_both_on_a_clash_and_holds_back_unconverted_cards() {
    let (a, b) = dirs("import");
    let c = card(KK, 1, "A", "B", Some(1));
    write_aged(&a.join("Same.png"), &c, 9);
    fs::write(a.join("sun.png"), card(KKS, 1, "A", "B", Some(1))).unwrap();
    fs::write(a.join("junk.png"), b"not a card").unwrap();
    fs::write(b.join("same.PNG"), &c).unwrap(); // identical, other case
    let mtime = fs::metadata(a.join("Same.png")).unwrap().modified().unwrap();
    let args = ["import", "--root", s(&a), "--to", s(&b)];

    let d = json(0, &args);
    assert_eq!((d["count"].as_u64(), d["renamed"].as_u64()), (Some(1), Some(1)));
    assert_eq!(len(&d["skipped"]), 2);
    assert!(a.join("Same.png").exists(), "dry-run must not move");

    let r = json(0, &[&args[..], &["--apply"]].concat());
    assert_eq!(r["moved"], 1);
    let moved = b.join("Same (2).png");
    assert_eq!(fs::metadata(&moved).unwrap().modified().unwrap(), mtime);
    assert!(b.join("same.PNG").exists() && !a.join("Same.png").exists());
    assert!(a.join("sun.png").exists() && a.join("junk.png").exists());

    assert_eq!(run(&["import", "--root", s(&a), "--to", s(&b.join("nope"))]).status.code(), Some(1));
    assert_eq!(run(&["import", "--root", s(&a), "--to", s(&a)]).status.code(), Some(1));
}

#[test]
fn auto_keeps_the_newest_per_group_and_spares_what_it_cannot_verify() {
    let (a, b) = dirs("auto");
    let c = card(KK, 1, "A", "B", Some(1));
    write_aged(&a.join("old.png"), &c, 9);
    write_aged(&a.join("new.png"), &recover(&c, b"other cover"), 1);
    write_aged(&a.join("mid.png"), &recover(&c, b"third"), 5);
    fs::write(a.join("unique.png"), card(KK, 1, "C", "D", Some(1))).unwrap();
    // Two ordinary pictures that merely share trailing bytes: not cards.
    let pic = common::fixture::png_prefix();
    fs::write(a.join("pic1.png"), [&pic[..], b"tail"].concat()).unwrap();
    fs::write(a.join("pic2.png"), [&recover(&pic, b"x")[..], b"tail"].concat()).unwrap();
    let db = b.join("i.sqlite");
    let args = ["auto", "--root", s(&a), "--db", s(&db), "--mode", "char"];

    let d = json(0, &args);
    assert_eq!((d["groups"].as_u64(), d["delete"].as_u64()), (Some(1), Some(2)));
    assert!(d["plan"][0]["keep"].as_str().unwrap().ends_with("new.png"));
    assert_eq!(len(&d["held_back"]), 2);
    assert!(a.join("old.png").exists(), "dry-run must not delete");
    let o = json(0, &[&args[..], &["--keep", "oldest"]].concat());
    assert!(o["plan"][0]["keep"].as_str().unwrap().ends_with("old.png"));

    // A card replaced since it was indexed is no longer a duplicate.
    fs::write(a.join("mid.png"), card(KK, 1, "E", "F", Some(1))).unwrap();
    let r = json(0, &[&args[..], &["--apply"]].concat());
    assert_eq!(r["deleted"], 1);
    assert_eq!(len(&r["held_back"]), 3);
    assert!(a.join("new.png").exists() && a.join("mid.png").exists() && !a.join("old.png").exists());
    assert!(a.join("pic1.png").exists() && a.join("pic2.png").exists() && a.join("unique.png").exists());
}

/// An offline share must be an error, not an empty library that wipes the index.
#[test]
fn an_unreachable_root_leaves_the_index_alone() {
    let (a, b) = dirs("offline");
    fs::write(a.join("c.png"), card(KK, 1, "A", "B", Some(1))).unwrap();
    let db = b.join("i.sqlite");
    json(0, &["scan", "--root", s(&a), "--db", s(&db), "--mode", "char"]);
    let gone = a.join("gone");
    assert_eq!(run(&["scan", "--root", s(&gone), "--db", s(&db), "--mode", "char"]).status.code(), Some(1));
    assert_eq!(run(&["auto", "--root", s(&gone), "--db", s(&db), "--mode", "char", "--apply"]).status.code(), Some(1));
    let again = json(0, &["scan", "--root", s(&a), "--db", s(&db), "--mode", "char"]);
    assert_eq!(again["new"], 0, "the indexed card must still be there");
}

/// The index is keyed by path text: another spelling of the same root must not
/// prune and re-hash the whole library.
#[cfg(windows)]
#[test]
fn another_spelling_of_the_root_reuses_the_index() {
    let (a, b) = dirs("spelling");
    fs::write(a.join("c.png"), card(KK, 1, "A", "B", Some(1))).unwrap();
    let db = b.join("i.sqlite");
    json(0, &["scan", "--root", s(&a), "--db", s(&db), "--mode", "char"]);
    let p = s(&a).replace('\\', "/");
    let odd = format!("{}{}/", p[..1].to_lowercase(), &p[1..]);
    let r = json(0, &["scan", "--root", &odd, "--db", s(&db), "--mode", "char"]);
    assert_eq!((r["new"].as_i64(), r["pruned"].as_i64()), (Some(0), Some(0)));
    let r = json(0, &["auto", "--root", &odd, "--db", s(&db), "--mode", "char"]);
    assert_eq!((r["scan"]["new"].as_i64(), r["scan"]["pruned"].as_i64()), (Some(0), Some(0)));
}

#[test]
fn intake_commands_reject_missing_misspelt_and_stray_arguments() {
    let (a, b) = dirs("strict");
    for args in [
        vec!["import", "--root", s(&a)],
        vec!["convert", "--root", s(&a)],
        vec!["auto", "--root", s(&a), "--db", "x.sqlite"],
        vec!["auto", "--root", s(&a), "--db", "x.sqlite", "--mode", "chars"],
        vec!["auto", "--root", s(&a), "--db", "x.sqlite", "--mode", "char", "--keep", "newst"],
        vec!["auto", "--root", s(&a), "--db", "x.sqlite", "--mode", "char", "--kep", "oldest"],
        vec!["import", "--root", s(&a), "--to", s(&b), "stray"],
        vec!["import", "--root", s(&a), "--to"],
    ] {
        assert_eq!(run(&args).status.code(), Some(2), "{args:?}");
    }
}

/// A stand-in converter that copies a canned answer, or, like the real one,
/// exits 0 having written nothing.
#[cfg(windows)]
#[test]
fn convert_removes_an_original_only_once_its_kk_card_is_good() {
    let (a, b) = dirs("convert");
    let canned = a.join("canned");
    fs::create_dir_all(&canned).unwrap();
    let sun = |n: &str| card(KKS, 1, n, "X", Some(1));
    let kk = |n: &str| card(KK, 1, n, "X", Some(1));
    for n in ["good one", "silent", "wrong", "cut", "left"] {
        fs::write(a.join(format!("{n}.png")), sun(n)).unwrap();
    }
    fs::write(canned.join("KKconv_good one.png"), kk("good one")).unwrap();
    fs::write(canned.join("KKconv_wrong.png"), kk("someone")).unwrap();
    let whole = kk("cut");
    fs::write(canned.join("KKconv_cut.png"), &whole[..whole.len() - 3]).unwrap();
    fs::write(a.join("KKconv_left.png"), kk("left")).unwrap(); // from an earlier run
    fs::write(b.join("KKconv_good one.png"), b"taken").unwrap();
    let conv = a.join("conv.cmd");
    fs::write(&conv, "@if exist \"canned\\KKconv_%~1\" copy /y \"canned\\KKconv_%~1\" \"KKconv_%~1\" >nul\r\n").unwrap();
    let args = ["convert", "--root", s(&a), "--to", s(&b), "--converter", s(&conv)];

    let d = json(0, &args);
    assert_eq!((len(&d["candidates"]), len(&d["skipped"])), (5, 1));
    assert!(!a.join("KKconv_good one.png").exists(), "dry-run must not convert");

    let r = json(1, &[&args[..], &["--apply"]].concat());
    assert_eq!((len(&r["converted"]), len(&r["errors"])), (2, 3), "{r}");
    assert!(!a.join("good one.png").exists() && !a.join("left.png").exists());
    assert_eq!(fs::read(b.join("KKconv_good one.png")).unwrap(), b"taken");
    assert_eq!(fs::read(b.join("KKconv_good one (2).png")).unwrap(), kk("good one"));
    assert_eq!(fs::read(b.join("KKconv_left.png")).unwrap(), kk("left"));
    for n in ["silent", "wrong", "cut"] {
        assert!(a.join(format!("{n}.png")).exists(), "{n} must be kept");
        assert!(!b.join(format!("KKconv_{n}.png")).exists());
    }
    assert_eq!(run(&["convert", "--root", s(&a), "--to", s(&b)]).status.code(), Some(1), "no converter in root");
}
