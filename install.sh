#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
# Download only official signed Linux releases. No sudo, no package-source changes.
# Keep the entire installer in a function: a truncated curl stream cannot run
# a partially downloaded function body.
main() (
    set -Eeuo pipefail
    umask 077
    die() { printf '安装失败：%s\n' "$*" >&2; exit 1; }
    say() { printf '%s\n' "$*"; }
    [[ $# == 0 ]] || die "此安装器不接收参数"
    [[ "$(uname -s)" == Linux && "$(uname -m)" == x86_64 ]] || die "目前仅发布 Linux x86_64 版"
    [[ "$EUID" != 0 ]] || die "请使用普通用户运行，不要 sudo"
    for cmd in curl python3 tar base64 flock timeout sort mktemp install; do
        command -v "$cmd" >/dev/null || die "缺少依赖：$cmd"
    done

    repo=https://github.com/NoRegret-L/tyut-keepalive
    api=https://api.github.com/repos/NoRegret-L/tyut-keepalive/releases/latest
    # Same trusted key as src-tauri/tauri.conf.json. CI checks consistency.
    public_key='dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEYzRTc5QzhDN0MzQUVGODUKUldTRjd6cDhqSnpuODhGUkNRZFFTZTYrSWY5NEJjcG1XdTVsQTY2bzZSaVJBNzF2ai90QS9WNnQK'
    download() {
        curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 \
            -fsSL --retry 2 --connect-timeout 15 --max-time 180 "$@"
    }
    version_pattern='^(0|[1-9][0-9]*)[.](0|[1-9][0-9]*)[.](0|[1-9][0-9]*)$'
    bin_dir="$HOME/.local/bin"
    target="$bin_dir/tyut-keepalive-cli"
    data_dir="${XDG_DATA_HOME:-$HOME/.local/share}/com.tyut.keepalive"
    service=com.tyut.keepalive.service
    mkdir -p "$bin_dir"
    [[ -d "$bin_dir" && -O "$bin_dir" && ! -L "$bin_dir" ]] || die "安装目录不安全：$bin_dir"
    [[ ! -L "$target" ]] || die "目标是符号链接，请使用原安装方式升级"
    if [[ -e "$target" ]]; then
        [[ -f "$target" && -O "$target" && -x "$target" ]] || die "已有目标不是当前用户的可执行文件"
    fi
    found="$(type -P tyut-keepalive-cli || true)"
    if [[ -n "$found" && ! "$found" -ef "$target" ]]; then
        die "PATH 中已有其他安装：$found；请先处理重复安装"
    fi
    lock="$bin_dir/.tyut-keepalive-install.lock"
    [[ ! -L "$lock" ]] || die "安装锁路径不安全"
    exec 9>"$lock"
    flock -n 9 || die "另一个安装器正在运行"
    stage="$(mktemp -d "$bin_dir/.tyut-install.XXXXXX")"
    old_version=
    had_old=0
    running=none
    stopped=0
    swapped=0
    lease=0
    success=0

    restart_service() {
        if [[ "$running" == systemd ]]; then
            systemctl --user start "$service"
        elif [[ "$running" == detached ]]; then
            "$target" start 9>&-
        fi
    }
    cleanup() {
        rc="$1"
        trap - EXIT INT TERM
        set +e
        if [[ "$lease" == 1 ]]; then exec 8>&-; fi
        if [[ "$success" == 0 ]]; then
            if [[ "$swapped" == 1 ]]; then
                if [[ "$stopped" == 1 ]]; then
                    if [[ "$running" == systemd ]]; then
                        systemctl --user stop "$service" >/dev/null 2>&1
                    else
                        timeout 35 "$target" stop >/dev/null 2>&1
                    fi
                fi
                if [[ "$had_old" == 1 ]]; then
                    if ! mv -fT "$stage/previous" "$target"; then
                        printf '无法恢复旧程序，备份保留于：%s\n' "$stage/previous" >&2
                        exit 1
                    fi
                else
                    rm -f -- "$target"
                fi
            fi
            if [[ "$stopped" == 1 ]]; then
                restart_service >/dev/null 2>&1 || printf '旧后台未能恢复，请手动启动。\n' >&2
            fi
        fi
        rm -rf -- "$stage"
        exit "$rc"
    }
    trap 'cleanup "$?"' EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM

    if [[ -e "$target" ]]; then
        had_old=1
        old_version="$(timeout 5 "$target" --version)"
        old_version="${old_version#tyut-keepalive-cli }"
        [[ "$old_version" =~ $version_pattern ]] || die "无法识别已有 CLI 版本"
    fi
    # API supplies only the tag; the payload URL is built from our fixed repo.
    tag="$(download "$api" | python3 -c 'import json,sys; r=json.load(sys.stdin); assert not r["draft"] and not r["prerelease"]; print(r["tag_name"])')"
    [[ "$tag" == v* && "${tag#v}" =~ $version_pattern ]] || die "最新正式版本号无效"
    version="${tag#v}"
    if [[ -n "$old_version" ]]; then
        [[ "$(printf '%s\n%s\n' "$old_version" "$version" | sort -V | tail -n 1)" == "$version" ]] || die "拒绝降级"
    fi
    if [[ "$old_version" == "$version" ]]; then
        say "已是最新版本：$version"
    else
        asset="TYUT-Keepalive-CLI-$tag-linux-x64.tar.gz"
        archive="$stage/$asset"
        signature="$archive.sig"
        if ! command -v minisign >/dev/null && [[ "$had_old" == 0 ]]; then
            die "首次安装需要 Minisign（Ubuntu/Debian：sudo apt install minisign）。安装器不会自动执行 sudo。"
        fi
        say "下载 TYUT Keepalive $tag..."
        download -o "$archive" "$repo/releases/download/$tag/$asset"
        download -o "$signature" "$repo/releases/download/$tag/$asset.sig"
        [[ -s "$archive" && -s "$signature" ]] || die "下载文件为空"
        if command -v minisign >/dev/null; then
            printf '%s' "$public_key" | base64 -d > "$stage/updater.pub"
            base64 -d < "$signature" > "$stage/signature.minisig"
            minisign -V -q -m "$archive" -p "$stage/updater.pub" -x "$stage/signature.minisig"
            # The verified comment must bind both the version and exact filename.
            python3 - "$stage/signature.minisig" "$version" "$asset" <<'PY'
import sys
from pathlib import Path
lines = Path(sys.argv[1]).read_text(encoding="ascii").splitlines()
comments = [line.removeprefix("trusted comment: ") if hasattr(line, "removeprefix")
            else line[len("trusted comment: "):]
            for line in lines if line.startswith("trusted comment: ")]
if len(comments) != 1:
    raise SystemExit("签名缺少唯一可信注释")
fields = comments[0].split("\t")
for key, expected in (("version:", sys.argv[2]), ("file:", sys.argv[3])):
    if [f[len(key):] for f in fields if f.startswith(key)] != [expected]:
        raise SystemExit("签名版本或文件名不匹配")
PY
        else
            # A previously installed, trusted CLI has its own embedded verifier.
            # Failure never falls back to a mere hash check.
            "$target" verify-update "$archive" "$signature"
        fi

        mkdir "$stage/package"
        tar -xzf "$archive" -C "$stage/package" --no-same-owner --no-same-permissions
        candidate="$stage/package/tyut-keepalive-cli"
        [[ -f "$candidate" && ! -L "$candidate" ]] || die "归档缺少 CLI"
        install -m 755 "$candidate" "$stage/new"
        [[ "$(timeout 5 "$stage/new" --version)" == "tyut-keepalive-cli $version" ]] || die "新程序版本不符或无法运行"
        if [[ "$had_old" == 1 ]]; then
            cp -p -- "$target" "$stage/previous"
        fi

        # Retain the exact signed archive (including MPL/third-party notices).
        notices="$HOME/.local/share/tyut-keepalive-install/$tag"
        mkdir -p "$notices"
        install -m 600 "$archive" "$notices/$asset"
        install -m 600 "$signature" "$notices/$asset.sig"

        # Preserve the existing launch mode. Do not touch unrelated services.
        if command -v systemctl >/dev/null; then
            unit_exec="$(systemctl --user show "$service" -p ExecStart --value 2>/dev/null || true)"
            if [[ -n "$unit_exec" && "$unit_exec" != *"path=$target ;"* ]]; then
                die "现有 systemd 服务使用其他程序路径，请先处理旧安装"
            fi
            unit_state="$(systemctl --user show "$service" -p ActiveState --value 2>/dev/null || true)"
            case "$unit_state" in
                active|activating|reloading)
                    [[ "$had_old" == 1 ]] || die "已有后台，但本地安装文件缺失"
                    running=systemd
                    ;;
                deactivating) die "后台正在停止，请稍后重试" ;;
            esac
        fi
        if [[ "$running" == none && "$had_old" == 1 ]] && timeout 35 "$target" status --json >/dev/null 2>&1; then
            running=detached
        fi
        case "$running" in
            systemd) stopped=1; systemctl --user stop "$service" ;;
            detached) stopped=1; timeout 35 "$target" stop ;;
        esac
        # The Rust service owns an OS file lock; never replace a running or
        # unresponsive instance or remove its lock inode.
        service_lock="$data_dir/service.lock"
        if [[ -e "$service_lock" || -L "$service_lock" ]]; then
            [[ -f "$service_lock" && -O "$service_lock" && ! -L "$service_lock" ]] || die "后台锁路径不安全"
            exec 8<>"$service_lock"
            flock -w 10 8 || die "后台仍在运行或无法停止，请先停止后台"
            lease=1
        fi
        mv -fT "$stage/new" "$target"
        swapped=1
        if [[ "$lease" == 1 ]]; then exec 8>&-; lease=0; fi
        if [[ "$stopped" == 1 ]]; then
            restart_service
            ready=0
            for ((i=0; i<15; i++)); do
                if timeout 3 "$target" status --json 2>/dev/null | python3 -c 'import json,sys; sys.exit(json.load(sys.stdin).get("appVersion") != sys.argv[1])' "$version" 2>/dev/null; then
                    ready=1
                    break
                fi
                sleep 1
            done
            [[ "$ready" == 1 ]] || die "新版后台健康检查失败，恢复旧程序"
        fi
        success=1
        say "安装完成：$tag"
    fi
    success=1

    # A pipeline cannot modify the invoking shell's environment. Configure
    # Bash/Zsh for subsequent shells and print the current-shell command.
    case ":$PATH:" in
        *":$bin_dir:"*) ;;
        *)
            line='export PATH="$HOME/.local/bin:$PATH"'
            case "${SHELL:-}" in
                */bash) rc="$HOME/.bashrc" ;;
                */zsh) rc="$HOME/.zshrc" ;;
                *) rc= ;;
            esac
            if [[ -n "$rc" && ! -L "$rc" ]] && { [[ ! -e "$rc" ]] || [[ -f "$rc" && -O "$rc" ]]; }; then
                if ! grep -Fxq "$line" "$rc" 2>/dev/null; then
                    if printf '\n%s\n' "$line" >> "$rc"; then
                        say "已配置后续 Shell 的 PATH：$rc"
                    else
                        say "无法自动配置 PATH，请自行添加。"
                    fi
                fi
            fi
            say "当前终端执行：$line"
            ;;
    esac
    say "检查版本：$target --version"
    say "首次使用：tyut-keepalive-cli setup；随后执行 start 和 autostart enable"
)

main "$@"
