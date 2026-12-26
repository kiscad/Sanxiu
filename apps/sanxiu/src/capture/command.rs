use super::*;
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fs,
    io::{Read, Write},
    path::Path,
};
use sanxiu_store::{backup::CapturePackage, space};

const HELP: &str = "writer capture bind | unbind | drain | save < input.json | list [QUERY] | show ID [VERSION] | versions ID | export ID NEW_DIR | pack NEW_FILE | inspect FILE | unpack FILE --apply";
pub(crate) fn command(args: &[OsString]) -> i32 {
    let Some(args) = args.iter().map(|s| s.to_str()).collect::<Option<Vec<_>>>() else {
        eprintln!("Invalid Unicode argument");
        return 1;
    };
    if args.as_slice() == ["--help"] {
        println!("{HELP}");
        return 0;
    }
    match execute(&args) {
        Ok(value) => {
            println!("{value}");
            0
        }
        Err(e) => {
            eprintln!("Capture · {e}");
            1
        }
    }
}
fn execute(args: &[&str]) -> Result<Value, Box<dyn std::error::Error>> {
    if args.iter().any(|s| s.trim().is_empty()) {
        return Err(HELP.into());
    }
    match args {
        ["inspect", path] => {
            let mut preview = json!(CapturePackage::preview(Path::new(path))?);
            preview["excludes"] = json!([
                "notes",
                "project_definitions",
                "device_bindings",
                "pending_deliveries"
            ]);
            preview["requires_empty_catalog"] = json!(true);
            return Ok(preview);
        }
        ["bind" | "unbind" | "drain" | "save" | "list"]
        | ["show" | "versions" | "list" | "pack", _]
        | ["show" | "export", _, _]
        | ["unpack", _, "--apply"] => {}
        _ => return Err(HELP.into()),
    }
    if sanxiu_store::preferences::ambiguous_vaults().is_some() {
        return Err("Select a vault first".into());
    }
    let root = data_dir();
    if !root.join("FORMAT").is_file() {
        return Err("Open or create your library in Sanxiu first".into());
    }
    if sanxiu_store::profile::needs_confirmation(&root)
        && std::env::var_os("SANXIU_ALLOW_SHARED_VAULT").as_deref()
            != Some(std::ffi::OsStr::new("1"))
    {
        return Err("Verify vault permissions first".into());
    }
    let input = if matches!(args, ["save"]) {
        let mut bytes = Vec::new();
        std::io::stdin()
            .take((92 << 20) + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > 92 << 20 {
            return Err("Input exceeds 92 MiB".into());
        }
        let mut input: CaptureInput = serde_json::from_slice(&bytes)?;
        if input.request_id.is_empty() {
            input.request_id = event_id()
        }
        Some(input)
    } else {
        None
    };
    let writer = WriterStore::open_exclusive(&root)?;
    if writer.is_read_only() {
        return Err("Vault read-only".into());
    }
    Ok(match args {
        ["bind"] => {
            bridge::bind(&root)?;
            json!({"bound":true})
        }
        ["unbind"] => {
            bridge::unbind(&root)?;
            json!({"bound":false})
        }
        ["drain"] => json!(bridge::drain(&root)?),
        ["pack", dest] => json!(CapturePackage::export(&writer, Path::new(dest))?),
        ["unpack", src, "--apply"] => {
            json!({"imported":CapturePackage::import(&writer,Path::new(src))?})
        }
        ["save"] => json!(CaptureStore::open(&root)?.save(input.unwrap())?),
        ["list", ..] => {
            let Some(db) = CaptureStore::open_existing(&root)? else {
                return Ok(json!([]));
            };
            json!(db.list(&Filter {
                query: args.get(1).copied().unwrap_or("").to_string(),
                view: "all".into(),
                limit: 100,
                ..Default::default()
            })?)
        }
        [cmd, id, rest @ ..] => {
            let db = CaptureStore::open_existing(&root)?.ok_or("No local captures")?;
            match *cmd {
                "show" => json!(db.get(id, rest.first().copied())?),
                "versions" => json!(db.revisions(id)?),
                "export" => {
                    export(&db, &db.get(id, None)?, Path::new(rest[0]))?;
                    json!({"exported":true})
                }
                _ => unreachable!(),
            }
        }
        _ => unreachable!(),
    })
}

fn original_url(url: &str) -> String {
    if (url.starts_with("https://") || url.starts_with("http://"))
        && !url.contains(['<', '>', '\n', '\r'])
    {
        format!("<{url}>")
    } else {
        String::new()
    }
}

fn plain(value: &str) -> String {
    let mut out = String::new();
    for c in value.chars() {
        if c.is_ascii_punctuation() {
            out.push('\\')
        }
        out.push(c)
    }
    out
}

/// Export only the requested reading version. Author notes and other
/// versions are intentionally excluded. Publish the complete directory once.
pub(super) fn export(
    db: &CaptureStore,
    article: &Article,
    dest: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    let path = std::path::absolute(dest)?;
    if path.try_exists()? {
        return Err("Choose a new folder · 目标已存在".into());
    }
    let parent = path.parent().ok_or("Invalid directory")?;
    if parent
        .canonicalize()?
        .starts_with(data_dir().canonicalize()?)
    {
        return Err("Choose a folder outside the vault".into());
    }
    let dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    let s = &article.summary;
    let (author, date) = attribution(article);
    let mut body = format!(
        "# {}\n\n{} · {} · {} · {}\n\n{}\n\n",
        plain(&s.title),
        plain(&author),
        s.platform,
        plain(&date),
        scope(s),
        original_url(&s.url)
    );
    for gap in &article.gaps {
        body += &format!("> {}\n\n", plain(gap))
    }
    let mut images = std::collections::HashMap::new();
    let posts = reader::Posts::new(article);
    for (index, b) in article.blocks.iter().enumerate() {
        let text = plain(&b.text);
        if b.kind == "image"
            && let Some((_, n)) = posts.get(&b.post_id)
        {
            body += &format!("第 {n} 帖配图    {}\n\n", plain(&b.author));
        }
        match b.kind.as_str() {
            "code" | "table" => {
                let fence = "`"
                    .repeat(3.max(1 + b.text.split(|c| c != '`').map(str::len).max().unwrap_or(0)));
                body += &format!("{fence}\n{}\n{fence}", b.text)
            }
            "image" if !b.image.is_empty() => {
                if !images.contains_key(&b.image) {
                    let bytes = fs::read(db.image_path(&b.image)?)?;
                    let ext = image::guess_format(&bytes)?
                        .extensions_str()
                        .first()
                        .ok_or("Unsupported image")?;
                    let file = format!("{}.{}", b.image, ext);
                    let mut f = fs::File::create_new(dir.path().join(&file))?;
                    f.write_all(&bytes)?;
                    f.sync_all()?;
                    images.insert(b.image.clone(), file);
                }
                body += &format!("![{}]({})", text, images[&b.image]);
            }
            "image" => body += &format!("> 缺图 · {text}"),
            "heading" => {
                body += &format!("{} {text}", "#".repeat((b.level as usize + 1).clamp(2, 6)))
            }
            "quote" | "gap" => body += &format!("> {}", text.replace('\n', "\n> ")),
            "list" => body += &format!("- {text}"),
            "post" => {
                let n = posts.number(index).unwrap();
                let parent = if let Some((_, number)) = posts.get(&b.parent_id) {
                    format!(" · 关联第 {number} 帖")
                } else if b.parent_id.is_empty() {
                    String::new()
                } else {
                    " · 上文未收录".into()
                };
                body += &format!(
                    "**第 {n} 帖 · {}** · {} · {}{parent}\n\n{text}",
                    plain(&b.author),
                    plain(&b.published),
                    reader::relation(&b.relation)
                )
            }
            _ => body += &text,
        }
        if !b.url.is_empty() {
            body += &format!("\n\n{}", original_url(&b.url))
        }
        body += "\n\n";
    }
    let mut out = fs::File::create_new(dir.path().join("article.md"))?;
    out.write_all(body.as_bytes())?;
    out.sync_all()?;
    space::publish_directory(dir, &path)?;
    Ok(())
}
