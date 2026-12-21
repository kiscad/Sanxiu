use super::*;

fn fake(root: &Path) -> Drive {
    let binary = root.join("rclone");
    if !binary.exists() {
        fs::write(
            &binary,
            r#"#!/bin/sh
set -eu
test "$1" = --config
profile=$2
cd "$(dirname "$0")"
shift 2
case " $* " in *--non-interactive*|*dummy-secret*) exit 9;; esac
if test -f error-log; then
    cat error-log >&2
    if test -f wait; then exec sleep 20; fi
    exit 9
fi
case "$1" in
config)
    grep -q '^scope = drive.file' "$profile"
    grep -q '^client_secret = dummy-secret$' "$profile"
    if test -f no-token; then exit 0; fi
    printf 'token = {"refresh_token":"abc"}\n' >> "$profile"
    ;;
lsjson)
    echo "$2" >> listings
    if test -f fail; then
        printf 'dummy-secret' >&2
        exit 9
    fi
    if test "$2" = "sanxiu:"; then
        if test -d Sanxiu; then echo '[{"Name":"Sanxiu","IsDir":true}]'; else echo '[]'; fi
    elif test -f objects.json; then
        case " $* " in
            *" --hash --hash-type SHA-256 "*)
                if test -f legacy; then
                    printf 'partial JSON'
                    echo 'Failed to read hash: hash type not supported' >&2
                    exit 1
                fi
                ;;
            *" --hash "*) test -f legacy;;
            *) exit 8;;
        esac
        cat objects.json
    elif test -f duplicate; then
        echo '[{"Name":"ab.bundle","IsDir":false},{"Name":"ab.bundle","IsDir":false}]'
    else
        printf '['
        sep=""
        for file in Sanxiu/*.bundle Sanxiu/*.object; do
            test -f "$file" || continue
            printf '%s{"Name":"%s","IsDir":false,"Size":%s}' "$sep" "${file#Sanxiu/}" "$(wc -c <"$file")"
            sep=,
        done
        printf ']'
    fi
    ;;
mkdir) mkdir Sanxiu;;
copyto)
    case "$3" in sanxiu:Sanxiu/*.bundle|sanxiu:Sanxiu/*.object) ;; *) exit 8;; esac
    test "$4" = --immutable
    test "$5" = --checksum
    set -C
    cat "$2" > "${3#sanxiu:}";;
cat)
    test "$3" = --count
    echo "$2 $4" >> reads
    if test -f pause-read; then exec sleep 20; fi
    if test -f overflow; then printf 'oversize'; else head -c "$4" "${2#sanxiu:}"; fi;;
*) exit 8;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    }
    Drive {
        config: root.join("private/rclone.conf"),
        binary,
        lock: OnceCell::new(),
        files: RefCell::default(),
        cancel: Arc::new(AtomicBool::new(false)),
    }
}

#[test]
fn names_are_flat_lowercase_hex_and_bounded() {
    assert!(valid_name("a1-27-eff.bundle"));
    assert!(valid_name("02-01-abcd.object"));
    assert!(valid_name(&format!("{}.bundle", "a".repeat(240))));
    assert!(!valid_name(&format!("{}.bundle", "a".repeat(241))));
    assert!(!valid_name(&format!("{}.object", "a".repeat(241))));
    for bad in [
        "../a.bundle",
        "a--b.bundle",
        "A.bundle",
        "-a.bundle",
        ".bundle",
        "a.bundle.tmp",
        "../a.object",
        "00.snapshot",
        "a.object.bundle",
        "a-.object",
    ] {
        assert!(!valid_name(bad));
    }
}

#[test]
fn persistent_login_immutable_bundles_and_local_disconnect() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("private")).unwrap();
    fs::write(root.join("private/client_secret.json"), r#"{"installed":{"client_id":"id.apps.googleusercontent.com","client_secret":"dummy-secret"}}"#).unwrap();
    let a = fake(root);
    assert!(!a.connected());
    a.connect().unwrap();
    assert!(a.connected());
    assert_eq!(
        root.join("private")
            .metadata()
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        a.config.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    let b = fake(root);
    assert!(b.connected());
    assert!(b.disconnect().is_err());
    drop(a);
    assert!(b.list().unwrap().is_empty());
    let input = root.join("input");
    let output = root.join("result");
    fs::write(&input, b"sample").unwrap();
    b.upload(&input, "ab.bundle").unwrap();
    assert_eq!(b.list().unwrap(), ["ab.bundle"]);
    assert!(b.upload(&input, "ab.bundle").is_err());
    assert!(b.download("ab.bundle", &output, 5).is_err());
    assert!(!output.exists());
    b.download("ab.bundle", &output, 6).unwrap();
    assert_eq!(fs::read(&output).unwrap(), b"sample");
    assert!(b.download("ab.bundle", &output, 6).is_err());
    fs::write(root.join("overflow"), "").unwrap();
    let oversized = root.join("oversized");
    assert!(b.download("ab.bundle", &oversized, 6).is_err());
    assert!(!oversized.exists());
    fs::write(root.join("duplicate"), "").unwrap();
    assert!(b.list().is_err());
    fs::write(root.join("fail"), "").unwrap();
    assert_eq!(b.list().unwrap_err(), TRANSFER_ERROR);
    b.disconnect().unwrap();
    assert!(!b.connected());
    assert!(root.join("Sanxiu/ab.bundle").is_file());
}

#[test]
fn cancellation_and_invalid_credentials_never_publish_a_session() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let drive = fake(root);
    fs::create_dir(root.join("private")).unwrap();
    fs::write(
        root.join("private/client_secret.json"),
        r#"{"installed":{"client_id":"id","client_secret":"bad\nvalue"}}"#,
    )
    .unwrap();
    assert_eq!(drive.connect().unwrap_err(), errors::CLIENT_FILE);
    assert!(!drive.config.exists());
    drive.cancel.store(true, Ordering::Relaxed);
    assert_eq!(drive.connect().unwrap_err(), CANCELLED);
}

pub(crate) fn with_client(root: &Path) -> Drive {
    let drive = fake(root);
    fs::create_dir(root.join("private")).unwrap();
    fs::write(root.join("private/client_secret.json"), r#"{"installed":{"client_id":"id.apps.googleusercontent.com","client_secret":"dummy-secret"}}"#).unwrap();
    drive
}

#[test]
fn immutable_object_batch_reuses_listing_and_explicit_list_refreshes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let drive = with_client(root);
    drive.connect().unwrap();
    let src = root.join("in");
    let content = [0xff, 7, 0, 4].repeat(300_000);
    fs::write(&src, &content).unwrap();
    let count = || {
        fs::read_to_string(root.join("listings"))
            .unwrap()
            .lines()
            .count()
    };
    drive.upload(&src, "01-ab.bundle").unwrap();
    assert_eq!(drive.list().unwrap(), ["01-ab.bundle"]);
    let before = count();
    for name in ["a0.object", "a1.object", "a2.object"] {
        drive.upload(&src, name).unwrap();
        assert!(drive.upload(&src, name).is_err());
        let dest = root.join(name);
        assert!(drive.download(name, &dest, 10).is_err());
        assert!(!dest.exists());
        drive.download(name, &dest, content.len() as u64).unwrap();
        assert_eq!(fs::read(dest).unwrap(), content);
    }
    assert_eq!(
        count(),
        before,
        "batch must not list the whole vault per object"
    );
    fs::write(root.join("Sanxiu/f1.object"), "peer").unwrap();
    assert_eq!(
        drive.list().unwrap(),
        [
            "01-ab.bundle",
            "a0.object",
            "a1.object",
            "a2.object",
            "f1.object"
        ]
    );
    assert_eq!(count(), before + 2);
    assert!(drive.upload(&src, "f1.object").is_err());
    assert_eq!(fs::read(root.join("Sanxiu/f1.object")).unwrap(), b"peer");
    fs::write(&src, "").unwrap();
    assert!(drive.upload(&src, "ff.object").is_err());
    assert!(!root.join("Sanxiu/ff.object").exists());
}

#[test]
fn verification_uses_one_fresh_listing_and_checks_all_available_digests() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let drive = with_client(root);
    drive.verify_objects(&BTreeMap::new()).unwrap();
    assert!(!root.join("listings").exists());
    drive.connect().unwrap();
    fs::create_dir(root.join("Sanxiu")).unwrap();
    let data = [0xb1; 546];
    let sha = format!("{:x}", Sha256::digest(data));
    let name = format!("02-aba0123456789def-{sha}.object");
    fs::write(root.join("Sanxiu").join(&name), data).unwrap();
    let other = format!("02-aba0123456789def-{}.object", "e".repeat(64));
    let expected = BTreeMap::from([(name.clone(), 546), (other.clone(), 125)]);
    let inventory = root.join("objects.json");
    let item = serde_json::json!({"Name": other, "IsDir":false, "Size":125, "Hashes": {"sha256":"e".repeat(64)}});
    for (size, hashes, valid) in [
        (546, serde_json::json!({"sha256":sha}), true),
        (546, serde_json::json!({"SHA-256":sha.to_uppercase()}), true),
        (546, serde_json::json!({"SHA-256":"invalid"}), false),
        (546, serde_json::json!({"sha256":"de".repeat(32)}), false),
        (0, serde_json::json!({"sha256":sha}), false),
        (-1, serde_json::json!({}), false),
        (547, serde_json::json!({"sha256":sha}), false),
    ] {
        let files =
            serde_json::json!([item, {"Name":name,"IsDir":false,"Size":size,"Hashes":hashes}]);
        fs::write(&inventory, files.to_string()).unwrap();
        drive.list().unwrap();
        let before = fs::read(root.join("listings")).unwrap();
        let result = drive.verify_objects(&expected);
        assert_eq!(result.is_ok(), valid);
        assert_eq!(fs::read(root.join("listings")).unwrap(), before);
    }
    for files in [
        serde_json::json!([item]),
        serde_json::json!([item, {"Name":name,"IsDir":false}]),
    ] {
        fs::write(&inventory, files.to_string()).unwrap();
        drive.list().unwrap();
        assert_eq!(drive.verify_objects(&expected).unwrap_err(), BAD_OBJECT);
    }
    assert!(
        !root.join("reads").exists(),
        "No readback needed with SHA-256"
    );
    fs::write(root.join("legacy"), "").unwrap();
    fs::write(
        &inventory,
        serde_json::json!([item, {"Name":name,"IsDir":false,"Size":546}]).to_string(),
    )
    .unwrap();
    drive.list().unwrap();
    drive.verify_objects(&expected).unwrap();
    assert_eq!(
        fs::read_to_string(root.join("reads")).unwrap(),
        format!("sanxiu:Sanxiu/{name} 547\n")
    );
}

#[test]
fn readback_without_sha_rejects_same_size_corruption_shrink_growth_and_cancellation() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let drive = with_client(root);
    drive.connect().unwrap();
    fs::create_dir(root.join("Sanxiu")).unwrap();
    let data = vec![0x70; 1_100_000];
    let name = format!("02-aba0123456789def-{:x}.object", Sha256::digest(&data));
    let path = root.join("Sanxiu").join(&name);
    fs::write(&path, &data).unwrap();
    let expected = BTreeMap::from([(name.clone(), data.len() as u64)]);
    let files = serde_json::json!([{"Name": name, "IsDir":false, "Size": data.len(), "Hashes":{"md5":"untrusted"}}]);
    fs::write(root.join("objects.json"), files.to_string()).unwrap();
    drive.list().unwrap();
    drive.verify_objects(&expected).unwrap();
    fs::write(&path, vec![0x71; data.len()]).unwrap();
    assert_eq!(drive.verify_objects(&expected).unwrap_err(), BAD_OBJECT);
    fs::write(&path, &data[1..]).unwrap();
    assert!(
        drive
            .verify_objects(&expected)
            .unwrap_err()
            .contains("不完整")
    );
    fs::write(&path, vec![0x70; data.len() + 1]).unwrap();
    assert!(
        drive
            .verify_objects(&expected)
            .unwrap_err()
            .contains("超过大小限制")
    );
    fs::write(root.join("pause-read"), "").unwrap();
    let reads = root.join("reads");
    fs::remove_file(&reads).unwrap();
    let cancel = drive.cancel.clone();
    let start = Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !reads.is_file() && start.elapsed() < Duration::from_secs(3) {
                std::thread::sleep(Duration::from_millis(10));
            }
            cancel.store(true, Ordering::Release);
        });
        assert_eq!(drive.verify_objects(&expected).unwrap_err(), CANCELLED);
    });
    assert!(reads.is_file());
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(drive.connected());
}

#[test]
fn oauth_diagnostics_never_reveal_logs_or_replace_an_existing_session() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let drive = with_client(root);
    drive.connect().unwrap();
    let original = fs::read(&drive.config).unwrap();
    for (message, expected) in [
        (
            "Failed to start auth webserver: listen tcp 127.0.0.1:53682: bind: address already in use",
            "53682",
        ),
        (
            "Failed to get token: oauth2: \"invalid_client\" \"Unauthorized\"",
            "未接受客户端",
        ),
        ("oauth2: redirect_uri_mismatch", "未接受客户端"),
        ("oauth authentication was cancelled", "取消"),
        (
            "Auth Error: access_denied: The user denied the request.",
            "授权被拒绝",
        ),
        (
            "failed to get token: Post https://oauth2.example/token: dial tcp: lookup: no such host",
            "网络或代理",
        ),
        ("Error: unknown flag: --no-output", "更新 rclone"),
        ("unrecognised failure", "授权失败"),
    ] {
        fs::write(root.join("error-log"), format!("client_secret=dummy-secret\n{message}\nBearer SECRET_TOKEN https://private.example/?code=arbitrary /private/file\n")).unwrap();
        let err = drive.connect().unwrap_err();
        assert!(err.contains(expected), "{err}");
        for secret in [
            "dummy-secret",
            "SECRET_TOKEN",
            "private",
            "arbitrary",
            "https://",
        ] {
            assert!(!err.contains(secret), "{err}");
        }
        assert_eq!(fs::read(&drive.config).unwrap(), original);
    }
    fs::remove_file(root.join("error-log")).unwrap();
    fs::write(root.join("no-token"), "").unwrap();
    assert_eq!(drive.connect().unwrap_err(), errors::MISSING_TOKEN);
    assert_eq!(fs::read(&drive.config).unwrap(), original);
    assert!(drive.connected());
}

#[test]
fn failed_browser_does_not_wait_for_an_unreachable_callback() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let drive = with_client(root);
    fs::write(root.join("wait"), "").unwrap();
    fs::write(root.join("error-log"), "ERROR: Failed to open browser automatically (exit status 3) - please go to the following link: http://127.0.0.1:53682/auth?state=private").unwrap();
    let started = Instant::now();
    assert_eq!(drive.connect().unwrap_err(), errors::BROWSER);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!drive.config.exists());
}

#[test]
fn missing_desktop_client_is_distinct_from_invalid_json_and_missing_program() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut drive = fake(root);
    fs::write(root.join("error-log"), "oauth2: invalid_client").unwrap();
    assert_eq!(drive.connect().unwrap_err(), errors::NO_CLIENT);
    let json = root.join("private/client_secret.json");
    fs::write(&json, r#"{"web":{"client_id":"dummy"}}"#).unwrap();
    assert_eq!(drive.connect().unwrap_err(), errors::DESKTOP_CLIENT);
    fs::write(&json, "not-json").unwrap();
    assert_eq!(drive.connect().unwrap_err(), errors::CLIENT_FILE);
    fs::remove_file(&json).unwrap();
    drive.binary = root.join("no-rclone");
    assert_eq!(drive.connect().unwrap_err(), errors::MISSING_RCLONE);
    assert!(!drive.config.exists());
}

#[test]
fn temporary_drive_failures_can_retry_but_quota_permissions_and_expired_tokens_pause() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let drive = with_client(root);
    drive.connect().unwrap();
    for (message, expected, retry) in [
        (
            "googleapi: Error 403: storageQuotaExceeded",
            "空间不足",
            false,
        ),
        ("googleapi: Error 403: userRateLimitExceeded", "频繁", true),
        (
            "googleapi: Error 403: insufficientFilePermissions",
            "权限不足",
            false,
        ),
        ("googleapi: Error 403: accessNotConfigured", "启用", false),
        ("googleapi: Error 503: backendError", "暂时不可用", true),
        (
            "oauth2: invalid_grant: Token has been expired or revoked.",
            "重新连接",
            false,
        ),
        ("dial tcp: i/o timeout", "请求超时", true),
        ("dial tcp: no such host", "网络或代理", true),
        ("unknown cause", "请求失败", false),
    ] {
        // Larger than the diagnostics buffer and a typical pipe.
        fs::write(
            root.join("error-log"),
            format!("{}\n{message} PRIVATE_TOKEN", "x".repeat(260_000)),
        )
        .unwrap();
        let err = drive.list().unwrap_err();
        assert!(err.contains(expected), "{err}");
        assert!(!err.contains("PRIVATE_TOKEN"));
        assert_eq!(retryable(&err), retry, "{err}");
        assert!(drive.connected());
    }
}

#[test]
fn finder_falls_back_to_homebrew_and_skips_missing_or_non_executable_helpers() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let bin = home.join(".local/bin");
    let brew = home.join("brew/bin");
    let search = std::env::join_paths([Path::new("."), home]).unwrap();
    let extra = [brew.to_str().unwrap()];
    let find = || find_rclone(Some(&search), Some(home), &extra);
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&brew).unwrap();
    for dir in [home, &bin, &brew] {
        fs::write(dir.join("rclone"), b"test").unwrap();
        fs::set_permissions(dir.join("rclone"), fs::Permissions::from_mode(0o600)).unwrap();
    }
    assert_eq!(find(), None);
    for dir in [&brew, &bin, home] {
        fs::set_permissions(dir.join("rclone"), fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(find(), Some(dir.join("rclone")));
    }
}
