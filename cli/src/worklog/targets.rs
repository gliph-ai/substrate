//! Build and preview targets (`substrate targets`): the apps a project can put on a device
//! and the web previews it can serve. The agent finds them once and saves them here, outside
//! the repository (they hold host names). At the end of a turn it asks which targets its
//! changes touch, rebuilds only those, and ends its reply with a `substrate-builds` block
//! that Sidra reads. The relay runs no build itself: the SessionStart hook only tells the
//! agent the rules.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{dir, git, project_for, sha};
use crate::config::{write_private, Paths};

/// The fence of the block at the end of a reply.
pub const BLOCK: &str = "substrate-builds";

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct Target {
    pub name: String,
    /// "app" or "web".
    pub kind: String,
    /// ios, visionos, macos, android or empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub platform: String,
    /// Folders or files, from the repository root, whose changes need a rebuild. Empty: the whole repository.
    #[serde(default)]
    pub paths: Vec<String>,
    /// The command that builds the target or starts its preview, run from the repository root.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub build: String,
    /// App: the https link that installs the build (an iOS manifest .plist, a TestFlight link, a download).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub install: String,
    /// App: the https page behind `install` that a person can open in a browser, on the install link's host.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub install_page: String,
    /// App: an https address that returns the id of the build now behind `install`, as plain text.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub build_url: String,
    /// Web: the preview address.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// An https address of the app's icon (a PNG), on the host of `install` or `url`. Sidra shows it on the row.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub icon: String,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct Store {
    pub targets: Vec<Target>,
    /// Target name → the fingerprint of its paths at its last build.
    #[serde(default)]
    pub built: HashMap<String, String>,
}

fn store_path(paths: &Paths, key: &str) -> PathBuf {
    dir(paths, "targets").join(format!("{}.json", sha(key)))
}

fn off_path(paths: &Paths) -> PathBuf {
    dir(paths, "targets").join("off")
}

pub fn set_off(paths: &Paths, off: bool) -> Result<()> {
    if off { write_private(&off_path(paths), b"")? } else { let _ = std::fs::remove_file(off_path(paths)); }
    Ok(())
}

fn load(paths: &Paths, key: &str) -> Option<Store> {
    serde_json::from_slice(&std::fs::read(store_path(paths, key)).ok()?).ok()
}

/// The repository of `cwd`: (key, root). An error outside a git repository.
fn repo(cwd: &str) -> Result<(String, String)> {
    let r = project_for(cwd);
    if r.head.is_empty() && r.branch.is_empty() {
        bail!("{cwd} is not in a git repository");
    }
    // The key is shared by every worktree; the files are those of the worktree the agent works in.
    let top = git(cwd, &["rev-parse", "--show-toplevel"]);
    Ok((r.key, if top.is_empty() { r.root } else { top }))
}

fn pathspec(t: &Target) -> Vec<&str> {
    if t.paths.is_empty() { vec!["."] } else { t.paths.iter().map(String::as_str).collect() }
}

/// The state of a target's paths: the name and content of every file git tracks or would
/// track there. An edit, a new file or a removed file changes it; a commit of the same bytes does not.
/// ponytail: it reads every file under the paths on each call. Hash through git's index if a large repository makes it slow.
pub fn fingerprint(root: &str, t: &Target) -> Result<String> {
    let spec = pathspec(t);
    // Raw output: a name may start with a space, so nothing is trimmed.
    let out = std::process::Command::new("git").arg("-C").arg(root).args(["ls-files", "-z", "-c", "-o", "--exclude-standard", "--"]).args(&spec)
        .stderr(std::process::Stdio::null()).output().map_err(|e| anyhow!("git ls-files: {e}"))?;
    // A failed listing is not an empty target: that would mark every change as built.
    if !out.status.success() { bail!("git could not list the files of {} in {root}", t.name); }
    let out = out.stdout;
    // Names as raw bytes: a name that is not UTF-8 still opens.
    use std::os::unix::ffi::OsStrExt;
    let mut names: Vec<Vec<u8>> = out.split(|b| *b == 0).filter(|n| !n.is_empty()).map(<[u8]>::to_vec).collect();
    // A file the target names itself counts even when git ignores it (a `.env.local`).
    names.extend(t.paths.iter().filter(|f| Path::new(root).join(f).is_file()).map(|f| f.as_bytes().to_vec()));
    names.sort();
    names.dedup();
    let mut h = Sha256::new();
    // A folder the target names that git ignores (a `vendor/` or `build-config/`): walked, since git lists nothing in it.
    for f in &t.paths {
        let p = Path::new(root).join(f);
        let pre = format!("{}/", f.trim_end_matches('/'));
        if p.is_dir() && !names.iter().any(|n| n.starts_with(pre.as_bytes()) || n == f.trim_end_matches('/').as_bytes()) {
            h.update(f.as_bytes());
            h.update([0]);
            hash_tree(&p, &mut h, 0);
        }
    }
    for f in names {
        let p = Path::new(root).join(std::ffi::OsStr::from_bytes(&f));
        let Ok(m) = std::fs::symlink_metadata(&p) else { continue }; // removed, not yet committed
        h.update(&f);
        h.update([0]);
        // A submodule: every file in it, the same way.
        if m.is_dir() { h.update(fingerprint(&p.to_string_lossy(), &Target::default())?); continue }
        // A link counts by where it points and, for a file, by what it points at.
        if m.is_symlink() { h.update(std::fs::read_link(&p).map(|l| l.as_os_str().as_bytes().to_vec()).unwrap_or_default()); h.update([0]); }
        let Ok(m) = std::fs::metadata(&p) else { continue };
        // A link to a folder: everything in that folder.
        if m.is_dir() { hash_tree(&p, &mut h, 0); continue }
        if !m.is_file() { continue }
        // The executable bit, as git records it.
        h.update([u8::from(std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o111 != 0)]);
        if let Ok(mut file) = std::fs::File::open(&p) { let _ = std::io::copy(&mut file, &mut h); }
    }
    Ok(hex::encode(h.finalize())[..32].to_string())
}

/// A folder outside git's view, by walking it: names, executable bits and contents. A link inside counts by where
/// it points and, for a file, by its contents. ponytail: no ignore rules; a link to a large folder reads all of it.
fn hash_tree(dir: &Path, h: &mut Sha256, depth: u8) {
    use std::os::unix::ffi::OsStrExt;
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut es: Vec<_> = rd.flatten().collect();
    es.sort_by_key(|e| e.file_name());
    for e in es {
        let Ok(m) = e.path().symlink_metadata() else { continue };
        h.update(e.file_name().as_bytes());
        h.update([0]);
        if m.is_symlink() {
            // Where it points and, for a file, what it points at (a folder behind a link is not walked, so a loop ends).
            h.update(std::fs::read_link(e.path()).map(|l| l.as_os_str().as_bytes().to_vec()).unwrap_or_default());
            if e.path().is_file() { if let Ok(mut f) = std::fs::File::open(e.path()) { let _ = std::io::copy(&mut f, h); } }
        } else if m.is_dir() && depth < 32 {
            hash_tree(&e.path(), h, depth + 1);
        } else if m.is_file() {
            h.update([u8::from(std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o111 != 0)]);
            if let Ok(mut f) = std::fs::File::open(e.path()) { let _ = std::io::copy(&mut f, h); }
        }
    }
}

/// The host of an http(s) address as a browser reads it, or None.
fn parse(s: &str, https_only: bool) -> Option<String> {
    let u = url::Url::parse(s).ok()?;
    let ok = u.scheme() == "https" || (!https_only && u.scheme() == "http");
    ok.then(|| u.host_str().map(str::to_string)).flatten().filter(|h| !h.is_empty() && !s.contains(char::is_whitespace))
}

fn is_url(s: &str, https_only: bool) -> bool {
    parse(s, https_only).is_some()
}

/// Both https, on one host.
fn same_host(a: &str, b: &str) -> bool {
    matches!((parse(a, true), parse(b, false)), (Some(x), Some(y)) if x == y)
}

pub fn validate(targets: &[Target]) -> Result<()> {
    for (i, t) in targets.iter().enumerate() {
        let n = &t.name;
        if n.trim().is_empty() || n.len() > 80 {
            bail!("target {i} needs a name of 1 to 80 characters");
        }
        if targets[..i].iter().any(|o| o.name == *n) {
            bail!("two targets are named \"{n}\"");
        }
        // Sidra fetches the icon only from the host it already talks to for this target.
        if !t.icon.is_empty() && !same_host(&t.icon, if t.kind == "web" { &t.url } else { &t.install }) {
            bail!("{n}: icon is an https address on the host of install or url");
        }
        match t.kind.as_str() {
            "app" => {
                if !is_url(&t.install, true) { bail!("{n}: an app target needs install, an https link"); }
                if !t.install_page.is_empty() && !same_host(&t.install_page, &t.install) {
                    bail!("{n}: install_page is an https page on the host of install");
                }
                if !t.build_url.is_empty() && !is_url(&t.build_url, true) { bail!("{n}: build_url is an https address"); }
            }
            "web" => if !is_url(&t.url, false) { bail!("{n}: a web target needs url, an http or https address") },
            k => bail!("{n}: kind is app or web, not \"{k}\""),
        }
        if t.paths.iter().any(|p| p.trim().is_empty() || p.starts_with('/') || p.split('/').any(|s| s == "..") || p.starts_with('-') || p.starts_with(':')) {
            bail!("{n}: paths are folders or files inside the repository");
        }
    }
    Ok(())
}

/// `substrate targets`: the saved targets, each with `affected` (its paths changed since its last build).
pub fn show(paths: &Paths, cwd: &str) -> Result<Value> {
    let (key, root) = repo(cwd)?;
    let Some(s) = load(paths, &key) else {
        return Ok(json!({"targets": null, "hint": "No targets are saved for this project. Find them and save them with `substrate targets set`."}));
    };
    let list = s.targets.iter().map(|t| {
        let mut v = serde_json::to_value(t).unwrap_or_default();
        v["affected"] = json!(s.built.get(&t.name) != Some(&fingerprint(&root, t)?));
        Ok(v)
    }).collect::<Result<Vec<Value>>>()?;
    Ok(json!({"targets": list}))
}

/// `substrate targets set`: replace the list (JSON `{"targets": [...]}` or the bare list). A kept target keeps its build mark
/// unless its build command, its paths or where its build goes changed.
pub fn set(paths: &Paths, cwd: &str, input: &str) -> Result<String> {
    let (key, _) = repo(cwd)?;
    let v: Value = serde_json::from_str(input).map_err(|e| anyhow!("the input is not JSON: {e}"))?;
    let targets: Vec<Target> = serde_json::from_value(if v.is_array() { v } else { v["targets"].clone() }).map_err(|e| anyhow!("targets: {e}"))?;
    validate(&targets)?;
    let mut built = load(paths, &key).map(|s| s.built).unwrap_or_default();
    // A mark stays only while the target still builds the same paths to the same place.
    let old = load(paths, &key).map(|s| s.targets).unwrap_or_default();
    let same = |t: &Target| old.iter().any(|o| o.name == t.name && o.build == t.build && o.kind == t.kind && o.platform == t.platform && o.paths == t.paths && o.install == t.install && o.url == t.url);
    built.retain(|name, _| targets.iter().any(|t| t.name == *name && same(t)));
    let n = targets.len();
    write_private(&store_path(paths, &key), &serde_json::to_vec_pretty(&Store { targets, built })?)?;
    if n == 0 {
        // An agent that found no target wrote the block anyway, with an empty list (seen 2026-12-11).
        return Ok(format!("No targets saved. This project has no builds to report: do not write a `{BLOCK}` block, in this turn or a later one."));
    }
    Ok(format!("{n} target{} saved.", if n == 1 { "" } else { "s" }))
}

/// `substrate targets built <name>`: the target now matches its paths.
pub fn built(paths: &Paths, cwd: &str, name: &str) -> Result<String> {
    let (key, root) = repo(cwd)?;
    let mut s = load(paths, &key).ok_or_else(|| anyhow!("no targets are saved for this project"))?;
    let t = s.targets.iter().find(|t| t.name == name).ok_or_else(|| anyhow!("no target is named \"{name}\""))?;
    s.built.insert(name.to_string(), fingerprint(&root, t)?);
    write_private(&store_path(paths, &key), &serde_json::to_vec_pretty(&s)?)?;
    Ok(format!("{name}: marked as built."))
}

/// A reply without its `substrate-builds` block (for the summariser).
pub fn strip_block(text: &str) -> String {
    let open = format!("```{BLOCK}");
    let Some(a) = text.rfind(&open) else { return text.to_string() };
    let end = text[a + open.len()..].find("```").map(|i| a + open.len() + i + 3).unwrap_or(text.len());
    format!("{}{}", text[..a].trim_end(), &text[end..]).trim_end().to_string()
}

/// What the SessionStart hook tells the agent. None when this is switched off, the folder
/// is not a repository, or the project is known to have no targets.
pub fn instructions(paths: &Paths, cwd: &str, exe: &str) -> Option<String> {
    if off_path(paths).exists() {
        return None;
    }
    let (key, _) = repo(cwd).ok()?;
    let known = load(paths, &key);
    if known.as_ref().is_some_and(|s| s.targets.is_empty()) {
        return None;
    }
    let cmd = format!("\"{exe}\" targets");
    let state = match &known {
        Some(s) => format!("Saved targets of this project: {}.", s.targets.iter().map(|t| format!("{} ({})", t.name, t.kind)).collect::<Vec<_>>().join(", ")),
        None => format!(
            "No targets are saved for this project yet. In your first turn that changes files, find them: read the build scripts, the project files and the docs. \
             An app target is an app this project can build and put on a device through a link. A script that makes a development build and serves it behind an install link (an `itms-services` manifest, an install page) is such a target even when the project also has a release process: search the scripts for one before you decide there is none. A web target is a site or web app with a preview address a person can open; a local development address counts. \
             Save them with `{cmd} set`, JSON on stdin: {{\"targets\":[{{\"name\":\"Example for iPhone\",\"kind\":\"app\",\"platform\":\"ios\",\"paths\":[\"App\",\"Packages\"],\
             \"build\":\"tools/publish.sh\",\"install\":\"https://host/ios/manifest.plist\",\"install_page\":\"https://host/ios/\",\"build_url\":\"https://host/ios/commit\",\"icon\":\"https://host/ios/icon.png\"}},\
             {{\"name\":\"Site\",\"kind\":\"web\",\"paths\":[\"site\"],\"build\":\"\",\"url\":\"https://example.test\"}}]}}. \
             `paths` are the folders whose changes need a rebuild. `install` is required for an app. `install_page` is optional: the page on the same host that a person opens in a browser to install the build, when the project has one. `build_url` is optional: an https address that returns the id of the build now behind the install link. \
             `icon` is optional: an https address of the app's icon as a PNG, on the same host as the install link or the preview (for a site, its apple-touch-icon). \
             Use only commands and links the project already has; do not invent a release process. If the project has no such target, save an empty list, write no block and do nothing more. \
             A target whose link already serves the current code needs no first build: mark it with `{cmd} built \"<name>\"`."),
    };
    Some(format!(
        "Substrate builds and previews (from the developer's Substrate relay on this machine). {state}\n\
         At the end of each turn in which you changed files of this repository:\n\
         1. Run `{cmd}`. It prints each target with `affected`: true when its paths changed since its last build.\n\
         2. Rebuild only the affected targets, each with its `build` command, then run `{cmd} built \"<name>\"`. Do not rebuild the others. \
         A build here makes a test build or a preview. Do not push, release or deploy for it; when the only way to build a target is a release, skip it and say so in `note`.\n\
         3. End your reply with one block, after all other text:\n\
         ```{BLOCK}\n\
         {{\"v\":1,\"changes\":[\"one short line for each change a user can see, at most 5\"],\"targets\":[\
         {{\"name\":\"Example for iPhone\",\"kind\":\"app\",\"platform\":\"ios\",\"status\":\"built\",\"version\":\"1.4.0\",\"build\":\"4c2922b\",\
         \"install\":\"https://host/ios/manifest.plist\",\"install_page\":\"https://host/ios/\",\"build_url\":\"https://host/ios/commit\",\"icon\":\"https://host/ios/icon.png\",\"note\":\"\"}},\
         {{\"name\":\"Site\",\"kind\":\"web\",\"status\":\"unchanged\",\"url\":\"https://example.test\"}}]}}\n\
         ```\n\
         `status` is built, failed or unchanged. List every saved target. For a failed build put the cause in `note`, one sentence. \
         `build` is the id of the build you made (a commit or a build number). Copy `install_page` and `icon` from the saved target when it has them. Write the JSON on one line. \
         In a turn that changed no files, and when no targets are saved, leave the block out.")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn sh(dir: &Path, cmd: &str) {
        assert!(Command::new("sh").arg("-c").arg(cmd).current_dir(dir).output().unwrap().status.success(), "{cmd}");
    }

    #[test]
    fn only_the_touched_target_is_affected() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { root: home.path().to_path_buf() };
        let d = tempfile::tempdir().unwrap();
        sh(d.path(), "git init -q && mkdir app site && echo a > app/a.swift && echo s > site/index.html && git add . && git -c user.name=t -c user.email=t@example.com commit -qm one");
        let cwd = d.path().to_str().unwrap();
        assert!(show(&paths, cwd).unwrap()["targets"].is_null());
        let list = r#"{"targets":[{"name":"Orchard for iPhone","kind":"app","platform":"ios","paths":["app"],"build":"true","install":"https://builds.example/ios/manifest.plist"},
            {"name":"Site","kind":"web","paths":["site"],"url":"http://orchard.test"}]}"#;
        assert_eq!(set(&paths, cwd, list).unwrap(), "2 targets saved.");
        let affected = |p: &Paths| -> Vec<bool> { show(p, cwd).unwrap()["targets"].as_array().unwrap().iter().map(|t| t["affected"].as_bool().unwrap()).collect() };
        assert_eq!(affected(&paths), [true, true], "never built");
        built(&paths, cwd, "Orchard for iPhone").unwrap();
        built(&paths, cwd, "Site").unwrap();
        assert_eq!(affected(&paths), [false, false]);
        sh(d.path(), "echo b >> app/a.swift");
        assert_eq!(affected(&paths), [true, false], "an unstaged edit");
        built(&paths, cwd, "Orchard for iPhone").unwrap();
        sh(d.path(), "echo new > site/new.html");
        assert_eq!(affected(&paths), [false, true], "an untracked file");
        sh(d.path(), "git add . && git -c user.name=t -c user.email=t@example.com commit -qm two");
        assert!(!affected(&paths)[0], "a commit of what was built changes nothing");
        sh(d.path(), "rm app/a.swift");
        assert!(affected(&paths)[0], "a removed file");
        sh(d.path(), "git checkout -q app/a.swift");
        // Names git quotes, and an ignored file the target names itself.
        let one = |p: &Paths, n: &str| show(p, cwd).unwrap()["targets"].as_array().unwrap().iter().find(|t| t["name"] == n).unwrap()["affected"].as_bool().unwrap();
        sh(d.path(), "echo x > 'site/é t.html' && echo .env > .gitignore && echo k=1 > .env");
        set(&paths, cwd, &list.replace("\"paths\":[\"site\"]", "\"paths\":[\"site\",\".env\"]")).unwrap();
        built(&paths, cwd, "Site").unwrap();
        sh(d.path(), "echo y >> 'site/é t.html'");
        assert!(one(&paths, "Site"), "a file git quotes");
        built(&paths, cwd, "Site").unwrap();
        sh(d.path(), "echo k=2 > .env");
        assert!(one(&paths, "Site"), "an ignored file the target names");
        built(&paths, cwd, "Site").unwrap();
        sh(d.path(), "chmod +x site/index.html");
        assert!(one(&paths, "Site"), "a new executable bit");
        built(&paths, cwd, "Site").unwrap();
        sh(d.path(), "echo v1 > outside.txt && ln -s ../outside.txt site/link.txt");
        built(&paths, cwd, "Site").unwrap();
        sh(d.path(), "echo v2 > outside.txt");
        assert!(one(&paths, "Site"), "the file a link points at");
        sh(d.path(), "mkdir shared && echo a > shared/a.css && ln -s ../shared site/assets");
        built(&paths, cwd, "Site").unwrap();
        sh(d.path(), "echo b > shared/a.css");
        assert!(one(&paths, "Site"), "a file inside a linked folder");
        sh(d.path(), "mkdir gen && echo a > gen/x.json && echo gen >> .gitignore");
        set(&paths, cwd, &list.replace("\"paths\":[\"site\"]", "\"paths\":[\"site\",\"gen\"]")).unwrap();
        built(&paths, cwd, "Site").unwrap();
        sh(d.path(), "echo b > gen/x.json");
        assert!(one(&paths, "Site"), "a file in an ignored folder the target names");
        set(&paths, cwd, list).unwrap();
        // A new list keeps the build mark of an unchanged target, not of one with a new build command.
        set(&paths, cwd, &list.replace("orchard.test", "orchard2.test")).unwrap();
        assert!(!affected(&paths)[0]);
        set(&paths, cwd, &list.replace("\"true\"", "\"make\"")).unwrap();
        assert!(affected(&paths)[0], "a new build command");
        built(&paths, cwd, "Orchard for iPhone").unwrap();
        set(&paths, cwd, &list.replace("builds.example/ios/manifest", "builds.example/ios2/manifest")).unwrap();
        assert!(affected(&paths)[0], "a new install link has no build yet");
        assert!(built(&paths, cwd, "Nothing").is_err());
        // A listing git refuses is an error, not an empty target.
        let bad = Target { name: "X".into(), kind: "web".into(), paths: vec![":(bad)x".into()], ..Default::default() };
        assert!(fingerprint(cwd, &bad).is_err());
    }

    #[test]
    fn a_bad_list_is_refused() {
        let t = |v: Value| validate(&serde_json::from_value::<Vec<Target>>(v).unwrap());
        let i = "https://x.example/a.plist";
        assert!(t(json!([{"name": "A", "kind": "app", "install": "http://x.example/a.plist"}])).is_err(), "an install link is https");
        assert!(t(json!([{"name": "A", "kind": "app", "install": "javascript:alert(1)"}])).is_err());
        assert!(t(json!([{"name": "A", "kind": "app"}])).is_err(), "an app has an install link");
        assert!(t(json!([{"name": "A", "kind": "web"}])).is_err(), "a web target has a url");
        assert!(t(json!([{"name": "A", "kind": "app", "install": i, "icon": "http://x.example/icon.png"}])).is_err(), "an icon is https");
        assert!(t(json!([{"name": "A", "kind": "app", "install": i, "install_page": "https://elsewhere.example/"}])).is_err(), "the install page is on the install host");
        assert!(t(json!([{"name": "A", "kind": "app", "install": i, "install_page": "http://x.example/"}])).is_err());
        assert!(t(json!([{"name": "A", "kind": "app", "install": i, "icon": "https://cdn.example/icon.png"}])).is_err(), "the icon is on the install host");
        assert!(t(json!([{"name": "A", "kind": "app", "install": i, "icon": "https://X.example:443/icon.png"}])).is_ok());
        assert!(t(json!([{"name": "A", "kind": "app", "install": i, "icon": "https://x.example@evil.example/icon.png"}])).is_err());
        assert!(t(json!([{"name": "A", "kind": "app", "install": i, "icon": "https://evil.example\\@x.example/icon.png"}])).is_err());
        assert!(t(json!([{"name": "A", "kind": "app", "install": i, "paths": [""]}])).is_err(), "an empty path");
        assert!(t(json!([{"name": "A", "kind": "app", "install": i, "paths": ["../other"]}])).is_err());
        assert!(t(json!([{"name": "A", "kind": "app", "install": i}, {"name": "A", "kind": "app", "install": i}])).is_err());
        assert!(t(json!([{"name": "A", "kind": "app", "install": i, "install_page": "https://x.example/ios/"}, {"name": "B", "kind": "web", "url": "http://orchard.test"}])).is_ok());
    }

    #[test]
    fn a_linked_worktree_counts_its_own_files() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { root: home.path().to_path_buf() };
        let d = tempfile::tempdir().unwrap();
        sh(d.path(), "git init -q main && cd main && mkdir app && echo a > app/a.swift && git add . && git -c user.name=t -c user.email=t@example.com commit -qm one && git worktree add -q ../wt");
        let wt = d.path().join("wt");
        let cwd = wt.to_str().unwrap();
        set(&paths, cwd, r#"[{"name":"A","kind":"app","paths":["app"],"install":"https://x.example/a.plist"}]"#).unwrap();
        built(&paths, cwd, "A").unwrap();
        sh(&wt, "echo b >> app/a.swift");
        assert_eq!(show(&paths, cwd).unwrap()["targets"][0]["affected"], true, "an edit in the worktree");
    }

    #[test]
    fn a_submodule_counts_by_its_files() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { root: home.path().to_path_buf() };
        let d = tempfile::tempdir().unwrap();
        let c = "git -c user.name=t -c user.email=t@example.com";
        sh(d.path(), &format!("git init -q lib && cd lib && echo a > a.c && git add . && {c} commit -qm one && cd .. && git init -q app && cd app \
            && {c} -c protocol.file.allow=always submodule add -q ../lib lib && {c} commit -qm two"));
        let app = d.path().join("app");
        let cwd = app.to_str().unwrap();
        set(&paths, cwd, r#"[{"name":"A","kind":"app","paths":["lib"],"install":"https://x.example/a.plist"}]"#).unwrap();
        let affected = || show(&paths, cwd).unwrap()["targets"][0]["affected"].as_bool().unwrap();
        sh(&app, "echo b >> lib/a.c");
        built(&paths, cwd, "A").unwrap();
        sh(&app, "echo c >> lib/a.c");
        assert!(affected(), "a second edit to a file already changed in the submodule");
    }

    #[test]
    fn instructions_follow_the_saved_state() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { root: home.path().to_path_buf() };
        let plain = tempfile::tempdir().unwrap();
        assert!(instructions(&paths, plain.path().to_str().unwrap(), "/bin/substrate").is_none(), "not a repository");
        let d = tempfile::tempdir().unwrap();
        sh(d.path(), "git init -q && echo a > a && git add . && git -c user.name=t -c user.email=t@example.com commit -qm one");
        let cwd = d.path().to_str().unwrap();
        let first = instructions(&paths, cwd, "/bin/substrate").unwrap();
        assert!(first.contains("No targets are saved") && first.contains("```substrate-builds") && first.contains("\"/bin/substrate\" targets set"));
        set(&paths, cwd, r#"[{"name":"Site","kind":"web","url":"https://orchard.test"}]"#).unwrap();
        assert!(instructions(&paths, cwd, "/bin/substrate").unwrap().contains("Saved targets of this project: Site (web)."));
        set_off(&paths, true).unwrap();
        assert!(instructions(&paths, cwd, "/bin/substrate").is_none());
        set_off(&paths, false).unwrap();
        assert!(set(&paths, cwd, "[]").unwrap().contains("do not write"), "no targets, no block");
        assert!(instructions(&paths, cwd, "/bin/substrate").is_none(), "a project without targets costs nothing");
    }

    #[test]
    fn the_block_is_cut_from_a_reply() {
        assert_eq!(strip_block("Done.\n\n```substrate-builds\n{\"v\":1}\n```\n"), "Done.");
        assert_eq!(strip_block("Done.\n```swift\nlet a = 1\n```"), "Done.\n```swift\nlet a = 1\n```");
    }
}
