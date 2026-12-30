use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::{TempDir, tempdir};

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    roster: PathBuf,
    db: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let temp = tempdir().unwrap();
        let root = temp.path().to_owned();
        Self {
            _temp: temp,
            roster: root.join("roster.json"),
            db: root.join("todo.sqlite"),
            root,
        }
    }
    fn program(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_botinuum"));
        c.arg("--db").arg(&self.db);
        c
    }
    fn roster(&self) -> Command {
        let mut c = self.program();
        c.args(["bot", "roster", "--file"])
            .arg(&self.roster)
            .arg("--json");
        c
    }
    fn ok(output: Output) -> Value {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
    fn bot(&self, id: &str, folder: &str) -> PathBuf {
        let dir = self.root.join(folder);
        let o = self
            .program()
            .args(["bot", "init", "--dir"])
            .arg(&dir)
            .args(["--id", id])
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        dir
    }
    fn register(&self, dir: &Path) -> Value {
        Self::ok(
            self.roster()
                .arg("add")
                .arg("--dir")
                .arg(dir)
                .output()
                .unwrap(),
        )
    }
    fn item(&self, bot: &str, title: &str) -> i64 {
        Self::ok(
            self.program()
                .args([
                    "--bot", bot, "add", "--key", title, "--title", title, "--json",
                ])
                .output()
                .unwrap(),
        )["id"]
            .as_i64()
            .unwrap()
    }
}

#[test]
fn roster_presentation_persists_without_touching_bots() {
    let f = Fixture::new();
    let a = f.bot("alpha", "first bot");
    let b = f.bot("beta", "second bot");
    let config = fs::read(a.join("bot.json")).unwrap();
    f.register(&a);
    f.register(&b);
    Fixture::ok(
        f.roster()
            .args(["folder", "--bot", "alpha", "--name", "Travail/Revue"])
            .output()
            .unwrap(),
    );
    Fixture::ok(
        f.roster()
            .args(["favorite", "--bot", "alpha", "--value", "true"])
            .output()
            .unwrap(),
    );
    f.register(&a); // idempotent and preserves presentation
    let list = Fixture::ok(f.roster().arg("list").output().unwrap());
    assert_eq!(list["bots"]["alpha"]["folder"], "Travail/Revue");
    assert_eq!(list["bots"]["alpha"]["favorite"], true);
    assert_eq!(list["bots"]["beta"]["favorite"], false);
    assert_eq!(fs::read(a.join("bot.json")).unwrap(), config);
    assert!(!f.root.join("Travail").exists());
    Fixture::ok(
        f.roster()
            .args(["folder", "--bot", "alpha", "--clear"])
            .output()
            .unwrap(),
    );
    Fixture::ok(
        f.roster()
            .args(["favorite", "--bot", "alpha", "--value", "false"])
            .output()
            .unwrap(),
    );
    let list = Fixture::ok(f.roster().arg("list").output().unwrap());
    assert!(list["bots"]["alpha"]["folder"].is_null());
    assert_eq!(list["bots"]["alpha"]["favorite"], false);
    Fixture::ok(
        f.roster()
            .args(["remove", "--bot", "alpha"])
            .output()
            .unwrap(),
    );
    assert!(a.join("bot.json").exists());
    assert_eq!(
        Fixture::ok(f.roster().arg("list").output().unwrap())["bots"]
            .as_object()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn search_scoped_unicode_and_numeric_readonly() {
    let f = Fixture::new();
    let alpha = f.bot("alpha", "a");
    let beta = f.bot("beta", "b");
    let _not_registered = f.bot("gamma", "c");
    fs::write(alpha.join("SOUL.md"), "Prioriser la révision").unwrap();
    fs::write(beta.join("SOUL.md"), "Mission distincte").unwrap();
    f.register(&beta);
    f.register(&alpha);
    assert!(!f.db.exists());
    let search = |query: &str| Fixture::ok(f.roster().args(["search", query]).output().unwrap());
    assert_eq!(
        search("RÉVISION"),
        serde_json::json!([{"kind":"bot","bot":"alpha","title":"alpha"}])
    );
    assert!(!f.db.exists(), "search must not create todo DB");
    let a = f.item("alpha", "Vérifier tests");
    let b = f.item("beta", "VÉRIFIER liens");
    let c = f.item("gamma", "Vérifier secret");
    let results = search("VÉRIFIER");
    assert_eq!(
        results,
        serde_json::json!([
            {"kind":"task","bot":"alpha","item":a,"title":"Vérifier tests","state":"todo"},
            {"kind":"task","bot":"beta","item":b,"title":"VÉRIFIER liens","state":"todo"}
        ])
    );
    assert_eq!(
        search(&format!("#{a}")),
        serde_json::json!([{"kind":"task","bot":"alpha","item":a,"title":"Vérifier tests","state":"todo"}])
    );
    assert_eq!(search(&format!("#{c}")), serde_json::json!([]));
}

#[test]
fn reject_duplicate_ids_stale_and_invalid_presentation() {
    let f = Fixture::new();
    let a = f.bot("alpha", "a");
    let other = f.bot("alpha", "other");
    f.register(&a);
    let unchanged = fs::read(&f.roster).unwrap();
    assert!(
        !f.roster()
            .arg("add")
            .arg("--dir")
            .arg(&other)
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !f.roster()
            .args(["folder", "--bot", "alpha", "--name", "../etc"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !f.roster()
            .args(["favorite", "--bot", "missing", "--value", "true"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(fs::read(&f.roster).unwrap(), unchanged);
    let mut config: Value = serde_json::from_slice(&fs::read(a.join("bot.json")).unwrap()).unwrap();
    config["id"] = "other".into();
    fs::write(a.join("bot.json"), serde_json::to_vec(&config).unwrap()).unwrap();
    let partial = f.roster().args(["search", "alpha"]).output().unwrap();
    assert!(partial.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&partial.stdout).unwrap(),
        serde_json::json!([])
    );
    assert!(String::from_utf8_lossy(&partial.stderr).contains("Recherche partielle, alpha"));
}

#[test]
fn concurrent_registry_writes_preserve_entries() {
    let f = Fixture::new();
    let a = f.bot("alpha", "a");
    let b = f.bot("beta", "b");
    let mut first = f
        .roster()
        .arg("add")
        .arg("--dir")
        .arg(&a)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut second = f
        .roster()
        .arg("add")
        .arg("--dir")
        .arg(&b)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    assert!(first.wait().unwrap().success());
    assert!(second.wait().unwrap().success());
    let list = Fixture::ok(f.roster().arg("list").output().unwrap());
    assert_eq!(list["bots"].as_object().unwrap().len(), 2);
}

#[cfg(unix)]
#[test]
fn refuse_link_and_registry_inside_bot() {
    let f = Fixture::new();
    let a = f.bot("alpha", "a");
    let path = a.join("unsafe.json");
    let o = f
        .program()
        .args(["bot", "roster", "--file"])
        .arg(&path)
        .arg("add")
        .arg("--dir")
        .arg(&a)
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(!path.exists());
    assert!(!a.join("unsafe.json.lock").exists());
    f.register(&a);
    let link = f.root.join("link.json");
    std::os::unix::fs::symlink(&f.roster, &link).unwrap();
    let o = f
        .program()
        .args(["bot", "roster", "--file"])
        .arg(&link)
        .arg("list")
        .output()
        .unwrap();
    assert!(!o.status.success());
}

#[test]
fn roster_rejects_nested_bot_roots() {
    let f = Fixture::new();
    let outer = f.bot("outer", "outer");
    let inner = f.bot("inner", "outer/inner");
    f.register(&outer);
    assert!(
        !f.roster()
            .arg("add")
            .arg("--dir")
            .arg(&inner)
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(
        Fixture::ok(f.roster().arg("list").output().unwrap())["bots"]
            .as_object()
            .unwrap()
            .len(),
        1
    );
}

#[cfg(unix)]
#[test]
fn registry_parent_cannot_be_writable_by_other_users() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let bot = f.bot("alpha", "a");
    let parent = f.root.join("shared");
    fs::create_dir(&parent).unwrap();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o777)).unwrap();
    let roster = parent.join("roster.json");
    let result = f
        .program()
        .args(["bot", "roster", "--file"])
        .arg(&roster)
        .args(["add", "--dir"])
        .arg(&bot)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(!roster.exists());
}
