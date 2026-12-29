#!/usr/bin/env bash
set -euo pipefail
umask 0027

releases=${WEATHERKIT_RELEASES:-/opt/weatherkit/releases}
local_origin=${WEATHERKIT_LOCAL_ORIGIN:-https://127.0.0.1:8787}
public_origin=${PUBLIC_ORIGIN:-}
service=weatherkit.service
action=${1:-}

if [[ $# != 2 || ( $action != install && $action != rollback ) || $EUID == 0 ]]; then
    printf '用法为 deploy.sh install <binary> 或 deploy.sh rollback <release.XXXXXXXX>\n' >&2
    exit 2
fi
if [[ ! -d $releases || ! -w $releases ]]; then
    printf '发布目录不存在或当前账号无权发布。\n' >&2
    exit 1
fi
exec {lock_fd}>"$releases/.deploy.lock"
flock -n "$lock_fd" || { printf '已有 WeatherKit 发布正在执行。\n' >&2; exit 1; }

if [[ $(systemctl show "$service" -p User --value) != weatherkit \
    || $(systemctl show "$service" -p Group --value) != weatherkit \
    || $(systemctl show "$service" -p ExecStart --value) != *"$releases/current/weatherkit"* ]]; then
    printf 'systemd 服务账号或 ExecStart 与发布目录不匹配。\n' >&2
    exit 1
fi

previous=
if [[ -L $releases/current ]]; then
    previous=$(readlink -- "$releases/current")
    if [[ ! $previous =~ ^release\.[a-zA-Z0-9]{8}$ || ! -x $releases/$previous/weatherkit ]]; then
        printf '找不到可回滚的当前发布。\n' >&2
        exit 1
    fi
elif [[ -e $releases/current || $action == rollback ]]; then
    printf 'current 必须是指向有效发布的符号链接。\n' >&2
    exit 1
fi

staged=
pending=
target=
switched=0
accepted=0

restart() {
    sudo -n /usr/bin/systemctl restart "$service"
}

switch() {
    ln -s -- "$1" "$pending" && mv -Tf -- "$pending" "$releases/current"
}

cleanup() {
    local rc=$?
    trap - EXIT INT TERM
    if (( switched && ! accepted )) && [[ $(readlink -- "$releases/current") == "$target" ]]; then
        if [[ -z $previous ]]; then
            printf '首次发布失败，停止服务并移除 current 链接。\n' >&2
            if ! sudo -n /usr/bin/systemctl stop "$service" || ! unlink -- "$releases/current"; then
                printf '首次发布清理失败，保留发布目录。\n' >&2
                exit 1
            fi
        else
            printf '发布校验失败，恢复 %s。\n' "$previous" >&2
            if switch "$previous"; then
                restart || printf '旧版本链接已恢复，服务重启失败。\n' >&2
            else
                printf '恢复链接失败，两个发布目录均已保留。\n' >&2
                exit 1
            fi
        fi
    fi
    if [[ -n $pending && -L $pending ]]; then unlink -- "$pending"; fi
    if (( ! accepted )) && [[ -n $staged && $(readlink -- "$releases/current") != "$target" ]]; then
        rm -f -- "$staged/weatherkit" "$staged/settings.json"
        rmdir -- "$staged"
    fi
    exit "$rc"
}

trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

if [[ $action == install ]]; then
    [[ -f $2 && -x $2 ]] || { printf '找不到可执行发布二进制。\n' >&2; exit 1; }
    staged=$(mktemp -d "$releases/release.XXXXXXXX")
    target=${staged##*/}
    install -m 0750 -- "$2" "$staged/weatherkit"
    chmod 0750 "$staged"
    setfacl -m g:weatherkit:rx -- "$staged" "$staged/weatherkit"
    settings_source=${WEATHERKIT_DEPLOY_CONFIG:-}
    if [[ -z $settings_source && -n $previous ]]; then
        previous_settings="$releases/$previous/settings.json"
        if [[ -e $previous_settings || -L $previous_settings ]]; then
            settings_source=$previous_settings
        fi
    fi
    if [[ -n $settings_source ]]; then
        [[ -f $settings_source && -r $settings_source ]] || {
            printf '无法读取发布设置文件。\n' >&2; exit 1;
        }
        install -m 0600 -- "$settings_source" "$staged/settings.json"
        setfacl -m g:weatherkit:r -- "$staged/settings.json"
    fi
else
    target=$2
    [[ $target =~ ^release\.[a-zA-Z0-9]{8}$ && -x $releases/$target/weatherkit ]] || {
        printf '找不到指定的回滚版本。\n' >&2
        exit 1
    }
fi

pending="$releases/.$target.$$.link"
switched=1
switch "$target"
restart

local_options=(--fail --silent --show-error --noproxy '*' --max-time 4)
if [[ -n ${WEATHERKIT_LOCAL_CA:-} ]]; then
    local_options+=(--cacert "$WEATHERKIT_LOCAL_CA")
else
    # The loopback probe defaults to the production certificate's IP-agnostic check.
    local_options+=(--insecure)
fi
if [[ -n ${WEATHERKIT_LOCAL_SOCKET:-} ]]; then local_options+=(--unix-socket "$WEATHERKIT_LOCAL_SOCKET"); fi
if [[ $local_origin == https://* ]]; then
    protocol=$(curl "${local_options[@]}" --http2 --retry 5 --retry-connrefused --retry-delay 1 \
        --output /dev/null --write-out '%{http_version}' "$local_origin/")
    [[ $protocol == 2 ]] || { printf '本机 HTTP/2 校验失败。\n' >&2; exit 1; }
fi
curl "${local_options[@]}" --http1.1 --retry 5 --retry-connrefused --retry-delay 1 --output /dev/null "$local_origin/"
curl "${local_options[@]}" --output /dev/null "$local_origin/modules/WeatherKit.sgmodule"
systemctl is-active --quiet "$service"
if [[ -n $public_origin ]]; then
    public_status=$(curl --fail --silent --show-error --no-location --retry 2 --max-time 8 \
        --output /dev/null --write-out '%{http_code}' "${public_origin%/}/?deploy-check=$(date +%s%N)")
    [[ $public_status == 200 ]] || {
        printf '公网首页校验失败，预期 HTTP 200，收到 HTTP %s。\n' "$public_status" >&2
        exit 1
    }
fi
if [[ -n ${WEATHERKIT_POST_DEPLOY_CHECK:-} ]]; then
    "$WEATHERKIT_POST_DEPLOY_CHECK"
fi
accepted=1
if [[ -n $previous ]]; then
    printf 'WeatherKit %s 已生效，上一版 %s 已保留。\n' "$target" "$previous"
else
    printf 'WeatherKit %s 已完成首次发布。\n' "$target"
fi
