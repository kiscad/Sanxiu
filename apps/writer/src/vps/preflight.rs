//! Explicit non-interactive check. Background polling never runs this:
//! a real hard-link probe writes a private temporary directory.
use super::*;

impl Vps {
    pub(crate) fn check_repository(&self) -> Result<String, String> {
        // Use the production listing parser and bound. This also checks
        // login banners, find -print0 and non-interactive authentication.
        let files = self.list()?;
        let script = format!(
            r#"{UPLOAD_TOOLS}
{DIGEST_TOOL}
[ -d {dir} ] || exit 33
[ ! -L {dir} ] && cd {dir} && [ -w . ] && [ -x . ] && [ -r . ] || exit 21
{OUTSIDE_VAULT}
nested=$(find . -name library.sqlite -print) || exit 29
[ -z "$nested" ] || exit 32
umask 077
tmp=$(mktemp -d ./.sanxiu-check-XXXXXXXXXX) || exit 22
cleanup() {{
    rm -f "$tmp/source/probe" "$tmp/probe"
    rmdir "$tmp/source" "$tmp"
}}
trap cleanup 0
trap 'exit 22' HUP INT TERM
mkdir "$tmp/source" && printf sanxiu > "$tmp/source/probe" || exit 22
(cd "$tmp" && ln source/probe .) || exit 30
bytes=$(wc -c < "$tmp/probe") && [ "$bytes" -eq 6 ] || exit 22
actual=$(digest < "$tmp/probe") || exit 28
[ "${{actual%% *}}" = "8f2181504ca3ac403267222259dc48db1eac6bd352fdaf5eef42df6a76af946d" ] || exit 23
cleanup || exit 22
trap - 0
mode=$(stat -c %a . 2>/dev/null || stat -f %Lp . 2>/dev/null) || mode=unknown
case "$mode" in [0-7][0-7][0-7]) ;; *) mode=unknown;; esac
printf 'checked %s' "$mode"
df -Pk . 2>/dev/null | {{
    read -r header && read -r device total used free percent mount || exit 0
    case "$percent" in *%) case "$free" in ''|*[!0-9]*) ;; *) printf ' %s' "$free";; esac;; esac
}}
printf '\n'"#,
            dir = self.quoted_dir,
        );
        let mut reply = Vec::new();
        self.run(&script, Stdio::null(), &mut reply, 128, LIST_TIMEOUT)?;
        let fields = std::str::from_utf8(&reply)
            .map_err(|_| INVALID_LIST)?
            .strip_suffix('\n')
            .ok_or(INVALID_LIST)?
            .split(' ')
            .collect::<Vec<_>>();
        let (mode, free) = match fields.as_slice() {
            ["checked", mode] => (*mode, None),
            ["checked", mode, free] => (
                *mode,
                free.parse::<u64>().ok().and_then(|k| k.checked_mul(1024)),
            ),
            _ => return Err(INVALID_LIST.into()),
        };
        let access = match mode {
            "700" => "0700".to_owned(),
            "unknown" => "unknown / 未知，请核实目录仅本人可用".to_owned(),
            mode if mode.len() == 3 && mode.bytes().all(|c| matches!(c, b'0'..=b'7')) => {
                format!("0{mode} · Review access / 请检查其他用户的访问权限，建议 0700")
            }
            _ => return Err(INVALID_LIST.into()),
        };
        let available = free
            .map(|bytes| format!("{bytes} B"))
            .unwrap_or_else(|| "unknown / 未知".into());
        let listing: usize = files.iter().map(|name| name.len() + 3).sum();
        let warning = if listing as u64 >= MAX_LIST * 9 / 10 {
            " · Listing near limit / 目录列表接近上限，请先归档"
        } else {
            ""
        };
        Ok(format!(
            "SSH OK · 主机密钥检查、非交互登录、列举、读写、SHA-256、硬链接通过\nDirectory mode / 目录权限 · {access}\nRemote free / 远端余量 · {available}\nSSH listing / 目录列表 · {listing}/{MAX_LIST} B{warning}"
        ))
    }
}
