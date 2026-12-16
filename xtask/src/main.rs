//! Workspace automation tasks: fixture generation, parity manifest validation, and env checks.

mod evidence;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

#[derive(Debug, Deserialize)]
struct ParityEntry {
    id: String,
    source: String,
    baseline: String,
    evidence: String,
    task: String,
    cases: Vec<String>,
    linux: String,
    mac_comparison: String,
}

#[derive(Debug, Serialize)]
struct GeneratedFixtureManifest {
    seed: u64,
    timezone: &'static str,
    frozen_clock: &'static str,
    fixtures: Vec<FixtureRecord>,
}

#[derive(Debug, Serialize)]
struct FixtureRecord {
    id: &'static str,
    name: &'static str,
    sha256: String,
    bytes: usize,
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives under workspace root")
        .to_path_buf()
}

fn run_parity(fail_on_missing: bool) -> Result<(), String> {
    let manifest_path = workspace_root().join("tests/parity/manifest.jsonl");
    let raw = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("failed to read {}: {e}", manifest_path.display()))?;

    let valid_linux = ["unimplemented", "failed", "partial", "passed", "blocked"];
    let valid_mac = [
        "pending",
        "observed_match",
        "observed_difference",
        "platform_substitute",
    ];

    let mut seen_ids = HashSet::new();
    let mut total = 0usize;
    let mut passed = 0usize;

    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let entry: ParityEntry = serde_json::from_str(trimmed)
            .map_err(|e| format!("line {}: invalid JSON: {e}", idx + 1))?;
        if entry.id.is_empty() || !seen_ids.insert(entry.id.clone()) {
            return Err(format!(
                "line {}: duplicate or empty id '{}'",
                idx + 1,
                entry.id
            ));
        }
        if entry.source.is_empty()
            || entry.baseline.is_empty()
            || entry.evidence.is_empty()
            || entry.task.is_empty()
        {
            return Err(format!(
                "line {}: missing required metadata in '{}'",
                idx + 1,
                entry.id
            ));
        }
        if entry.cases.is_empty() && fail_on_missing {
            return Err(format!(
                "line {}: entry '{}' has no test cases",
                idx + 1,
                entry.id
            ));
        }
        if !valid_linux.contains(&entry.linux.as_str()) {
            return Err(format!(
                "line {}: invalid linux status '{}'",
                idx + 1,
                entry.linux
            ));
        }
        if !valid_mac.contains(&entry.mac_comparison.as_str()) {
            return Err(format!(
                "line {}: invalid mac_comparison status '{}'",
                idx + 1,
                entry.mac_comparison
            ));
        }
        total += 1;
        if entry.linux == "passed" {
            passed += 1;
        }
    }

    if total == 0 && fail_on_missing {
        return Err("parity manifest is empty".into());
    }

    evidence::all_cases()?;
    println!(
        "parity metadata OK: {} historical entries ({} declared linux passed, not replayed)",
        total, passed
    );
    Ok(())
}

fn write_json_fixture(
    dir: &Path,
    filename: &str,
    value: &serde_json::Value,
) -> Result<(String, usize), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let sha = format!("{:x}", hasher.finalize());
    fs::write(dir.join(filename), &bytes).map_err(|e| e.to_string())?;
    Ok((sha, bytes.len()))
}

fn run_fixtures(seed: u64) -> Result<(), String> {
    let out_dir = workspace_root().join("tests/fixtures/generated");
    fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;

    let f1 = serde_json::json!({
        "id": "F1",
        "seed": seed,
        "groups": [
            {"id": "notes-inbox", "name": "Inbox", "sheets": [{"id": "N0", "source": "", "keywords": []}]},
            {"id": "notes-travel", "name": "旅行", "sheets": [
                {"id": "N1", "source": "雨中写信", "keywords": ["雨", "城市"], "created_days_ago": 8, "modified_days_ago": 0}
            ], "children": [
                {"id": "notes-east", "name": "东岸", "sheets": [
                    {"id": "N2", "source": "海风", "keywords": ["城市"], "created_days_ago": 0, "modified_days_ago": 0}
                ]}
            ]},
            {"id": "notes-other", "name": "其他", "sheets": [
                {"id": "N3", "source": "雨", "keywords": []}
            ]}
        ]
    });

    let f2 = serde_json::json!({
        "id": "F2",
        "seed": seed,
        "project": {
            "id": "P",
            "group": "G",
            "order": "manual",
            "glued": [["A", "B"]],
            "sheets": [
                {"id": "A", "material": false, "source": "# 卷首\n(toc)\n## 潮汐\n潮起++内部意见++(fn)", "footnote": "海图", "note": "仅供参考"},
                {"id": "B", "material": false, "source": "## 归航\n### 尾声\n潮落 [潮汐] (img)", "link_target": "潮汐"},
                {"id": "M", "material": true, "source": "SENTINEL_MATERIAL_M"}
            ],
            "extras": {
                "pending": [{"id": "X", "source": "SENTINEL_EXTRAS_X"}],
                "templates": [{"id": "T", "source": "SENTINEL_TEMPLATE_T"}]
            }
        }
    });

    let f3 = serde_json::json!({
        "id": "F3",
        "seed": seed,
        "cases": [
            {"name": "cjk_emoji", "text": "中A🙂尾", "valid_bytes": [0, 3, 4, 8, 11]},
            {"name": "ime_replace", "text": "A🙂Z", "valid_bytes": [0, 1, 5, 6]},
            {"name": "combining_acute", "text": "e\u{0301}", "valid_bytes": [0, 3]},
            {"name": "precomposed_acute", "text": "é", "valid_bytes": [0, 2]},
            {"name": "family_zwj", "text": "中👩‍👧(fn)尾", "valid_bytes": [0, 3, 14, 15, 16, 17, 18, 21]},
            {"name": "literal_fffc", "text": "前\u{FFFC}后", "valid_bytes": [0, 3, 6, 9]},
            {"name": "code_fn", "text": "`(fn)`", "valid_bytes": [0, 1, 2, 3, 4, 5, 6]}
        ]
    });

    let (sha1, len1) = write_json_fixture(&out_dir, "F1.json", &f1)?;
    let (sha2, len2) = write_json_fixture(&out_dir, "F2.json", &f2)?;
    let (sha3, len3) = write_json_fixture(&out_dir, "F3.json", &f3)?;

    let manifest = GeneratedFixtureManifest {
        seed,
        timezone: "Asia/Shanghai",
        frozen_clock: "2026-12-14T10:00:00+08:00",
        fixtures: vec![
            FixtureRecord {
                id: "F1",
                name: "F1.json",
                sha256: sha1,
                bytes: len1,
            },
            FixtureRecord {
                id: "F2",
                name: "F2.json",
                sha256: sha2,
                bytes: len2,
            },
            FixtureRecord {
                id: "F3",
                name: "F3.json",
                sha256: sha3,
                bytes: len3,
            },
        ],
    };

    let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
    fs::write(out_dir.join("manifest.json"), manifest_bytes).map_err(|e| e.to_string())?;
    println!("generated fixtures F1..F3 in {}", out_dir.display());
    Ok(())
}

fn run_check_env() -> Result<(), String> {
    let rustc = Command::new("rustc")
        .arg("-Vv")
        .output()
        .map_err(|e| e.to_string())?;
    println!("{}", String::from_utf8_lossy(&rustc.stdout).trim());
    let has_fc = Command::new("pkg-config")
        .args(["--exists", "fontconfig"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    println!(
        "fontconfig.pc: {}",
        if has_fc {
            "present"
        } else {
            "missing (use RUST_FONTCONFIG_DLOPEN=1)"
        }
    );
    println!(
        "session={} desktop={} wayland={} display={}",
        env::var("XDG_SESSION_TYPE").unwrap_or_default(),
        env::var("XDG_CURRENT_DESKTOP").unwrap_or_default(),
        env::var("WAYLAND_DISPLAY").unwrap_or_default(),
        env::var("DISPLAY").unwrap_or_default(),
    );
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let res = match args.first().map(String::as_str) {
        Some("parity") => {
            let fail = args.iter().any(|a| a == "--fail-on-missing");
            run_parity(fail).and_then(|()|match args.iter().position(|v|v=="--evidence"){
                None=>Ok(()),
                Some(i)=>args.get(i+1).ok_or_else(||"missing evidence directory".to_string()).and_then(|dir|evidence::verify(Path::new(dir),fail)),
            })
        }
        Some("replay")=>match &args[1..]{
            []=>evidence::replay(None),
            [flag,name] if flag=="--case"=>evidence::replay(Some(name)),
            _=>Err("usage: xtask replay [--case <id or test>]".into()),
        }
        Some("fixtures") => {
            let seed = args
                .windows(2)
                .find(|w| w[0] == "--seed")
                .and_then(|w| w[1].parse::<u64>().ok())
                .unwrap_or(42);
            run_fixtures(seed)
        }
        Some("check-env") => run_check_env(),
        _ => Err(
            "usage: xtask <fixtures [--seed N] | parity [--fail-on-missing] [--evidence DIR] | replay [--case ID] | check-env>".into(),
        ),
    };

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("xtask error: {msg}");
            ExitCode::FAILURE
        }
    }
}
