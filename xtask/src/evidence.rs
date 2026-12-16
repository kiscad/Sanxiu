//! Fresh Linux test evidence, distinct from historical parity declarations.
//! Never read user settings or put raw stdout, paths or drafts into evidence.
use super::*;
use std::collections::BTreeMap;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct Results {
    id: String,
    status: String,
    cases: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Run {
    revision: String,
    source_sha256: String,
    manifest_sha256: String,
    rustc: String,
    host: String,
    command: Vec<String>,
    selection: Option<String>,
    passed: bool,
    elapsed_ms: u128,
    trace_sha256: String,
    results: Vec<Results>,
    desktop: BTreeMap<String, String>,
}

fn digest(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn command_output(tool: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(tool)
        .args(args)
        .current_dir(workspace_root())
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!("could not query {tool}"));
    }
    String::from_utf8(output.stdout)
        .map(|s| s.trim().to_owned())
        .map_err(|e| e.to_string())
}

fn source_hash() -> Result<String, String> {
    let mut files = command_output(
        "git",
        &[
            "ls-files",
            "-co",
            "-z",
            "--exclude-standard",
            "--",
            "apps",
            "crates",
            "xtask",
            "Cargo.toml",
            "Cargo.lock",
            "tests/parity",
            "rust-toolchain.toml",
            ".cargo",
        ],
    )?
    .split_terminator('\0')
    .map(String::from)
    .collect::<Vec<_>>();
    files.sort();
    files.dedup();
    let mut hasher = Sha256::new();
    for file in files {
        let path = workspace_root().join(&file);
        if path.is_file() {
            hasher.update(file);
            hasher.update([0]);
            hasher.update(Sha256::digest(fs::read(path).map_err(|e| e.to_string())?));
        }
    }
    Ok(format!("{:x}", hasher.finalize()))
}

pub(super) fn all_cases() -> Result<BTreeMap<String, Vec<String>>, String> {
    let mut cases = BTreeMap::new();
    for name in ["manifest.jsonl", "r3.jsonl"] {
        let path = workspace_root().join("tests/parity").join(name);
        for line in fs::read_to_string(path)
            .map_err(|e| e.to_string())?
            .lines()
            .filter(|line| !line.is_empty())
        {
            #[derive(Deserialize)]
            struct Row {
                id: String,
                cases: Vec<String>,
            }
            let row: Row = serde_json::from_str(line).map_err(|e| e.to_string())?;
            if row.id.is_empty()
                || row.cases.is_empty()
                || row.cases.iter().any(|name| {
                    name.is_empty()
                        || !name
                            .chars()
                            .all(|c| c.is_alphanumeric() || matches!(c, '_' | ':'))
                })
                || row.cases.iter().collect::<HashSet<_>>().len() != row.cases.len()
                || cases.insert(row.id.clone(), row.cases).is_some()
            {
                return Err(format!("invalid parity mapping {}", row.id));
            }
        }
    }
    for n in 1..=30 {
        let id = format!("R3-{n:02}");
        if !cases.contains_key(&id) {
            return Err(format!("missing parity mapping {id}"));
        }
    }
    Ok(cases)
}

fn selected(
    all: &BTreeMap<String, Vec<String>>,
    selector: Option<&str>,
) -> Result<BTreeMap<String, Vec<String>>, String> {
    let Some(selector) = selector else {
        return Ok(all.clone());
    };
    let prefix = format!("{}_", selector.to_lowercase());
    let mut map = BTreeMap::new();
    for (id, cases) in all {
        if id == selector {
            map.insert(id.clone(), cases.clone());
        } else {
            let names = cases
                .iter()
                .filter(|case| {
                    case.as_str() == selector || case.to_lowercase().starts_with(&prefix)
                })
                .cloned()
                .collect::<Vec<_>>();
            if !names.is_empty() {
                map.insert(id.clone(), names);
            }
        }
    }
    if map.is_empty() {
        return Err(format!("unknown parity id or test {selector}"));
    }
    Ok(map)
}

type Trace = BTreeMap<String, String>;
const DESKTOPS: [&str; 5] = ["X11", "Wayland", "XWayland", "Fcitx5", "Mac"];

fn parse_trace(stdout: &str) -> Trace {
    let mut tests = Trace::new();
    for line in stdout.lines() {
        let Some((name, status)) = line
            .strip_prefix("test ")
            .and_then(|s| s.split_once(" ... "))
        else {
            continue;
        };
        let status = status
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_end_matches(',');
        if !matches!(status, "ok" | "FAILED" | "ignored")
            || !name
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | ':'))
        {
            continue;
        }
        let prior = tests.insert(name.to_string(), status.to_string());
        if prior.is_some() {
            tests.insert(name.to_string(), "ambiguous".to_string());
        }
    }
    tests
}

fn outcomes(map: &BTreeMap<String, Vec<String>>, trace: &Trace) -> Vec<Results> {
    map.iter()
        .map(|(id, cases)| {
            let mut status = "passed";
            for case in cases {
                if case.ends_with("_manual_desktop") {
                    status = "not_run";
                    break;
                }
                let matches = trace
                    .iter()
                    .filter(|(name, _)| *name == case || name.rsplit("::").next() == Some(case))
                    .collect::<Vec<_>>();
                status = match matches.as_slice() {
                    [(_, value)] if value.as_str() == "ok" => status,
                    [(_, value)] if value.as_str() == "FAILED" => "failed",
                    [(_, value)] if value.as_str() == "ignored" => "ignored",
                    [] => "missing",
                    _ => "ambiguous",
                };
                if status != "passed" {
                    break;
                }
            }
            Results {
                id: id.clone(),
                status: status.to_string(),
                cases: cases.clone(),
            }
        })
        .collect()
}

fn artifacts() -> Result<PathBuf, String> {
    let root = workspace_root()
        .join("artifacts")
        .join(command_output("git", &["rev-parse", "--short", "HEAD"])?);
    let path = root.join(format!(
        "parity-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_micros()
    ));
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    fs::create_dir(&path).map_err(|e| e.to_string())?;
    Ok(path)
}

fn cargo_command(map: &BTreeMap<String, Vec<String>>, selector: Option<&str>) -> Vec<String> {
    let mut args =
        "cargo test --locked --workspace --no-fail-fast -- --test-threads=1 --color never"
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
    if selector.is_some() {
        let mut names = map.values().flatten().cloned().collect::<Vec<_>>();
        names.sort();
        names.dedup();
        args.extend(names);
    }
    args
}

pub(super) fn replay(selector: Option<&str>) -> Result<(), String> {
    run_parity(true)?;
    let all = all_cases()?;
    let map = selected(&all, selector)?;
    if map
        .values()
        .flatten()
        .all(|s| s.ends_with("_manual_desktop"))
    {
        return Err("desktop-only case, record the session using tests/parity/README.md".into());
    }
    let revision = command_output("git", &["rev-parse", "HEAD"])?;
    let rustc = command_output("rustc", &["--version"])?;
    let source_sha256 = source_hash()?;
    let dir = artifacts()?;
    let root = dir.join("sandbox");
    let args = cargo_command(&map, selector);
    let mut cmd = Command::new(&args[0]);
    if env::var_os("CARGO_PROFILE_DEV_DEBUG").is_none() {
        cmd.env("CARGO_PROFILE_DEV_DEBUG", "0");
    }
    cmd.args(&args[1..]).current_dir(workspace_root());
    let home = PathBuf::from(env::var_os("HOME").ok_or("HOME not set")?);
    for (key, suffix) in [("CARGO_HOME", ".cargo"), ("RUSTUP_HOME", ".rustup")] {
        if env::var_os(key).is_none() {
            cmd.env(key, home.join(suffix));
        }
    }
    for (key, sub) in [
        ("HOME", "home"),
        ("TMPDIR", "tmp"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_CACHE_HOME", "cache"),
        ("XDG_STATE_HOME", "state"),
    ] {
        let path = root.join(sub);
        fs::create_dir_all(&path).map_err(|e| e.to_string())?;
        cmd.env(key, path);
    }
    cmd.env("SEED", "42")
        .env("WRITER_REVIEW_ROOT", &root)
        .env("RUST_FONTCONFIG_DLOPEN", "1")
        .env_remove("WRITER_DATA_DIR")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("XDG_RUNTIME_DIR")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .stderr(std::process::Stdio::inherit());
    let start = Instant::now();
    let output = cmd.output().map_err(|e| e.to_string())?;
    let elapsed_ms = start.elapsed().as_millis();
    let trace = parse_trace(&String::from_utf8_lossy(&output.stdout));
    fs::remove_dir_all(&root).map_err(|e| e.to_string())?;
    let log = serde_json::to_vec_pretty(&trace).map_err(|e| e.to_string())?;
    let results = outcomes(&map, &trace);
    let passed = output.status.success()
        && !trace.is_empty()
        && results
            .iter()
            .all(|r| matches!(r.status.as_str(), "passed" | "not_run"))
        && source_hash()? == source_sha256;
    let desktop = DESKTOPS
        .into_iter()
        .map(|platform| (platform.to_string(), "not_run".to_string()))
        .collect();
    let run = Run {
        revision,
        source_sha256,
        manifest_sha256: digest(serde_json::to_vec(&all).unwrap()),
        rustc,
        host: format!("{}-{}", env::consts::ARCH, env::consts::OS),
        command: args,
        selection: selector.map(String::from),
        passed,
        elapsed_ms,
        trace_sha256: digest(&log),
        results,
        desktop,
    };
    fs::write(dir.join("trace.json"), log).map_err(|e| e.to_string())?;
    fs::write(
        dir.join("run.json"),
        serde_json::to_vec_pretty(&run).unwrap(),
    )
    .map_err(|e| e.to_string())?;
    println!("evidence {}", dir.display());
    for r in &run.results {
        if r.status != "passed" {
            println!("{} {}", r.id, r.status);
        }
    }
    if !passed {
        return Err("command failed, unmapped results, or source changed during run".into());
    }
    verify(&dir, false)
}

pub(super) fn verify(dir: &Path, all_required: bool) -> Result<(), String> {
    let read = |name: &str| fs::read(dir.join(name)).map_err(|e| format!("missing {name}: {e}"));
    let run: Run = serde_json::from_slice(&read("run.json")?).map_err(|e| e.to_string())?;
    let raw = read("trace.json")?;
    let trace: Trace = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    let all = all_cases()?;
    let selected = selected(&all, run.selection.as_deref())?;
    if all_required && run.selection.is_some() {
        return Err("partial replay, rerun without --case".into());
    }
    if !run.passed
        || run.revision != command_output("git", &["rev-parse", "HEAD"])?
        || run.source_sha256 != source_hash()?
        || run.manifest_sha256 != digest(serde_json::to_vec(&all).unwrap())
        || run.trace_sha256 != digest(raw)
        || run.command != cargo_command(&selected, run.selection.as_deref())
        || run.rustc != command_output("rustc", &["--version"])?
        || run.results != outcomes(&selected, &trace)
        || run
            .results
            .iter()
            .any(|r| !matches!(r.status.as_str(), "passed" | "not_run"))
        || run.host != format!("{}-{}", env::consts::ARCH, env::consts::OS)
        || run.desktop.len() != DESKTOPS.len()
        || DESKTOPS
            .iter()
            .any(|name| run.desktop.get(*name).map(String::as_str) != Some("not_run"))
        || trace.is_empty()
        || trace
            .values()
            .any(|v| !matches!(v.as_str(), "ok" | "ignored"))
    {
        return Err("stale, failed or inconsistent replay evidence".into());
    }
    println!(
        "verified {} test results, {} automated parity entries, {} desktop entries not run",
        trace.values().filter(|s| s.as_str() == "ok").count(),
        run.results.iter().filter(|r| r.status == "passed").count(),
        run.results.iter().filter(|r| r.status == "not_run").count()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn evidence_requires_exact_unambiguous_success() {
        let map = BTreeMap::from([("A".to_string(), vec!["t01".to_string()])]);
        let status = |stdout: &str| outcomes(&map, &parse_trace(stdout)).remove(0).status;
        assert_eq!(status("test module::t01 ... ok"), "passed");
        assert_eq!(status("test t01_more ... ok"), "missing");
        assert_eq!(status("test t01 ... FAILED"), "failed");
        assert_eq!(status("test t01 ... ignored, requires tools"), "ignored");
        assert_eq!(status("test t01 ... ok\ntest mod::t01 ... ok"), "ambiguous");
    }
}
