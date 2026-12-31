# Embedded in the CLI and passed to sudo's /bin/sh. No paths or code from stdin.
set -efu
PATH=/usr/sbin:/usr/bin:/sbin:/bin
LC_ALL=C
export PATH LC_ALL
umask 077
mode=$1
unit_contents=$2
config=/etc/arise/arise.toml
token=/etc/arise/telegram_bot_token
binary=/usr/local/bin/arise
legacy_binary=/usr/local/bin/arised
unit=/etc/systemd/system/arise.service
grants=/etc/sudoers.d/arise-cli
legacy_grants=/etc/sudoers.d/arise

fail() { echo "arise deployment: $*" >&2; exit 1; }
exists() { [ -e "$1" ] || [ -L "$1" ]; }
trusted() {
    [ ! -L "$1" ] && [ "$(stat -c %u -- "$1")" = 0 ] || return 1
    case "$(stat -c %a -- "$1")" in
        *[2367]?|*?[2367]) return 1 ;;
    esac
}
regular() { [ -f "$1" ] && trusted "$1"; }
systemctl_value() {
    systemctl show --property="$1" --value arise.service ||
        fail "cannot read systemd service state"
}
check_account() {
    account=$(getent passwd arise) || fail "missing dedicated service account"
    case "$account" in
        *:/usr/sbin/nologin) ;;
        *) fail "the arise account must use /usr/sbin/nologin";;
    esac
    uid=$(id -u arise) && gid=$(id -g arise) && groups=$(id -G arise) ||
        fail "cannot inspect the dedicated service account"
    [ "$uid" != 0 ] && [ "$gid" != 0 ] && [ "$gid" = "$groups" ] &&
        [ "$(id -gn arise)" = arise ] ||
        fail "the arise account requires its own primary group and no supplementary groups"
}
check_unit() {
    fragment=$(systemctl_value FragmentPath) || exit 1
    drop_ins=$(systemctl_value DropInPaths) || exit 1
    [ "$fragment" = "$unit" ] && [ -z "$drop_ins" ] ||
        fail "unexpected systemd unit or drop-in; review the existing installation before migrating"
}
receive() {
    case "$2" in ''|*[!0-9]*) fail "invalid deployment stream";; esac
    dd bs=64K count="$2" iflag=count_bytes,fullblock status=none of="$1" &&
        [ "$(stat -c %s -- "$1")" = "$2" ] || fail "incomplete deployment stream"
}
start_service() {
    systemctl "$@" arise.service && systemctl is-active --quiet arise.service
}
quiesce_retry() {
    if [ "$state" = auto-restart ]; then
        # A scheduled retry could otherwise start with only some of the new files.
        service_attempted=1
        systemctl stop arise.service || fail "could not pause the automatic restart"
    fi
}
activate_if_needed() {
    case "$state:$mode" in
        active:*|auto-restart:*|*:update-restart)
            service_attempted=1
            start_service restart || fail "could not restart arise.service; inspect the journal"
            if [ "$state" = active ]; then
                echo "arise.service restarted."
            else
                echo "arise.service started."
            fi
            ;;
        *) echo "arise.service was stopped and was not started.";;
    esac
}
capture_grants() {
    if [ "$1" = 1 ] &&
        printf '%s\n' "$2" | grep -Eq '^User arise is not allowed to run sudo on [^[:space:]]+\.$'; then
        : >"$3"
    elif [ "$1" = 0 ]; then
        printf '%s\n' "$2" |
            awk '/^User arise may run the following commands on / { listing = 1; next }
                listing && NF { sub(/^[[:space:]]+/, ""); print }' |
            sort >"$3"
    else
        fail "cannot verify effective sudo grants for arise"
    fi
}
verify_grants() {
    policy=$(visudo -c 2>&1) || fail "the full sudoers policy did not pass visudo"
    printf '%s\n' "$policy" | grep -Fxq "$grants: parsed OK" ||
        fail "the full sudoers policy does not include $grants"
    exists "$grants" ||
        fail "missing managed sudo grants file $grants; cannot verify the unmanaged baseline"
    regular "$grants" || fail "unsafe CLI-managed sudoers file"
    mv -T -- "$grants" "$grants_stage/managed-aside" ||
        fail "cannot temporarily move managed sudo grants for baseline verification"
    listing_status=0
    listing=$(sudo -n -l -U arise 2>&1) || listing_status=$?
    mv -T -- "$grants_stage/managed-aside" "$grants" ||
        fail "cannot restore managed sudo grants after baseline verification"
    capture_grants "$listing_status" "$listing" "$grants_stage/baseline"
    sed 's/^arise ALL=//' "$1" | sort >"$grants_stage/expected"
    listing_status=0
    listing=$(sudo -n -l -U arise 2>&1) || listing_status=$?
    capture_grants "$listing_status" "$listing" "$grants_stage/effective"
    sort "$grants_stage/baseline" "$grants_stage/expected" >"$grants_stage/combined"
    cmp -s "$grants_stage/combined" "$grants_stage/effective" ||
        fail "effective sudo grants for arise differ from the exact selected commands plus unmanaged host grants"
}

rollback() {
    if [ "$mode" = setup ]; then
        if [ "$unit_installed" = 1 ]; then
            if [ "$service_attempted" = 1 ]; then
                systemctl disable --now arise.service || return 1
            fi
            rm -f -- "$unit" || return 1
            systemctl daemon-reload || result=1
        fi
        if [ "$binary_installed" = 1 ]; then rm -f -- "$binary" || result=1; fi
        if [ "$settings_installed" = 1 ]; then
            rm -f -- "$config" "$token" && rmdir /etc/arise || result=1
        fi
        if [ "$account_attempted" = 1 ]; then
            if getent passwd arise >/dev/null; then userdel arise || result=1; fi
            if getent group arise >/dev/null; then groupdel arise || result=1; fi
        fi
    else
        if [ "$migration" = 1 ]; then
            if [ "$service_attempted" = 1 ] && [ "$unit_installed" = 1 ] &&
                ! systemctl stop arise.service; then
                echo "arise deployment: could not stop arise.service; retaining $binary" >&2
                result=1
            fi
            if [ "$unit_installed" = 1 ]; then
                mv -T -- "$unit_stage/previous" "$unit" || return 1
                systemctl daemon-reload || return 1
            fi
            # A failed stop can leave a process or pending job using the new executable.
            if [ "$binary_installed" = 1 ] && [ "$result" = 0 ]; then
                rm -f -- "$binary" || result=1
            fi
        elif [ "$binary_installed" = 1 ]; then
            mv -T -- "$binary_stage/previous" "$binary" || result=1
        fi
        if [ "$grants_installed" = 1 ]; then
            rm -f -- "$grants" || result=1
        fi
        if [ "$settings_installed" = 1 ]; then
            mv -T -- "$settings_stage/previous-config" "$config" || result=1
            mv -T -- "$settings_stage/previous-token" "$token" || result=1
        fi
        if [ "$grants_installed" = 1 ] && [ -f "$grants_stage/previous" ]; then
            mv -T -- "$grants_stage/previous" "$grants" || result=1
        fi
        if [ "$service_attempted" = 1 ] && [ "$result" = 0 ]; then
            if [ "$state" = active ] || [ "$state" = auto-restart ]; then
                if ! start_service restart; then
                    echo "arise deployment: previous files restored, but the service could not restart; retry explicitly with arise update --restart after inspecting the journal" >&2
                fi
            else
                systemctl stop arise.service || result=1
            fi
        fi
    fi
    [ "$result" = 0 ]
}

finish() {
    status=$?
    trap - EXIT
    trap '' HUP INT TERM
    set +e
    result=0
    if [ "$status" != 0 ] && ! rollback; then
        echo "arise deployment: rollback incomplete; administrator recovery required (see README)" >&2
        for stage in "$settings_stage" "$binary_stage" "$unit_stage" "$grants_stage"; do
            if [ -d "$stage" ]; then echo "arise deployment: retained staging directory $stage" >&2; fi
        done
    else
        rm -rf -- ${settings_stage:+"$settings_stage"} ${binary_stage:+"$binary_stage"} \
            ${unit_stage:+"$unit_stage"} ${grants_stage:+"$grants_stage"}
    fi
    exit "$status"
}

[ "$(id -u)" = 0 ] || fail "deployment requires root"
for dir in / /etc /etc/systemd /etc/systemd/system /usr /usr/local /usr/local/bin; do
    [ -d "$dir" ] && trusted "$dir" || fail "unsafe system directory: $dir"
done
# Lock a trusted directory descriptor to serialize deployment without a writable lock path.
exec 9</etc
flock -x 9
if [ "$mode" = enable ]; then
    for path in "$unit" "$config" "$token"; do
        exists "$path" ||
            fail "arise is not fully installed; run arise setup for a new installation or see the README for partial setup recovery"
    done
else
    states=$(systemctl show --property=ActiveState --property=SubState arise.service) ||
        fail "cannot read systemd service state"
    state=$(printf '%s\n' "$states" | sed -n 's/^ActiveState=//p')
    substate=$(printf '%s\n' "$states" | sed -n 's/^SubState=//p')
    case "$state:$substate" in
        active:?*|inactive:?*|failed:?*) ;;
        activating:auto-restart|activating:auto-restart-queued) state=auto-restart;;
        *) fail "unexpected service state ($state/$substate)";;
    esac
fi

migration=0
case "$mode" in
    setup)
        [ "$state" != auto-restart ] || fail "existing service is retrying; use arise update for a complete installation"
        for path in /etc/arise "$unit" "$binary" "$legacy_binary" "$legacy_grants" "$grants"; do
            if exists "$path"; then
                fail "existing or partial installation; use arise update for a complete installation"
            fi
        done
        fragment=$(systemctl_value FragmentPath) || exit 1
        drop_ins=$(systemctl_value DropInPaths) || exit 1
        [ -z "$fragment" ] && [ -z "$drop_ins" ] ||
            fail "another systemd unit or drop-in already exists"
        ;;
    enable|update|update-restart|apply|recovery|switch)
        check_account
        [ -d /etc/arise ] && trusted /etc/arise || fail "unsafe or missing /etc/arise"
        for path in "$unit" "$config" "$token"; do
            regular "$path" || fail "unsafe or missing system file: $path"
        done
        [ "$(stat -c '%a:%g' -- "$token")" = 600:0 ] || fail "unsafe credential permissions"
        if printf '%s' "$unit_contents" | cmp -s - "$unit"; then
            if [ "$mode" = enable ]; then
                regular "$binary" && [ -x "$binary" ] ||
                    fail "missing or unsafe executable; run arise update to repair the installation"
            else
                regular "$binary" || fail "unsafe or missing system file: $binary"
            fi
        elif printf '%s' "$5" | cmp -s - "$unit"; then
            case "$mode" in
                update|update-restart) ;;
                enable) fail "run arise update to migrate the legacy installation before enable";;
                switch) fail "run arise update to migrate the legacy installation before switch";;
                *) fail "run arise update to migrate the legacy installation before apply";;
            esac
            regular "$legacy_binary" && [ -x "$legacy_binary" ] ||
                fail "unsafe or missing legacy executable: $legacy_binary"
            if exists "$binary"; then
                fail "migration destination already exists: $binary"
            fi
            migration=1
        else
            fail "custom systemd unit; review and migrate it before using the CLI"
        fi
        check_unit
        ;;
    *) fail "invalid deployment mode";;
esac

if [ "$mode" = enable ]; then
    reload=$(systemctl_value NeedDaemonReload) || exit 1
    [ "$reload" = no ] || fail "systemd unit needs reloading; have an administrator review the installation"
    start_service enable --now || fail "could not enable/start arise.service; inspect the journal"
    exit 0
fi

if [ "$mode" = recovery ] || [ "$mode" = switch ]; then
    [ -d /etc/sudoers.d ] && trusted /etc/sudoers.d || fail "unsafe sudoers directory"
    if exists "$legacy_grants"; then
        fail "legacy recovery grants are managed separately; have an administrator review the migration"
    fi
    if exists "$grants"; then
        regular "$grants" || fail "unsafe CLI-managed sudoers file"
    fi
    visudo -c >/dev/null 2>&1 || fail "the existing full sudoers policy did not pass visudo"
fi

case "$3" in ''|*[!0-9]*) fail "invalid deployment PID";; esac
case "$4" in ''|*[!0-9]*) fail "invalid deployment descriptor";; esac
[ "$(stat -c %u -- "/proc/$3")" = "${SUDO_UID:?invoke via sudo}" ] &&
    [ "$(readlink -- "/proc/$3/fd/$4")" = '/memfd:arise-deploy (deleted)' ] ||
    fail "deployment data is unavailable"
exec 0<"/proc/$3/fd/$4"
IFS=' ' read -r config_size token_size binary_size extra || fail "missing deployment stream"
[ -z "$extra" ] || fail "invalid deployment stream"
case "$mode" in
    update|update-restart) [ "$config_size:$token_size" = 0:0 ] || fail "update does not accept settings";;
    apply|recovery) [ "$binary_size" = 0 ] || fail "apply does not accept an executable";;
    switch)
        [ "$config_size" != 0 ] && [ "$token_size" != 0 ] && [ "$binary_size" != 0 ] ||
            fail "switch requires an executable, configuration and token";;
esac

settings_stage=
binary_stage=
unit_stage=
grants_stage=
account_attempted=0
settings_installed=0
binary_installed=0
unit_installed=0
grants_installed=0
service_attempted=0
trap finish EXIT
trap 'exit 1' HUP INT TERM

if [ "$mode" = setup ] || [ "$mode" = apply ] || [ "$mode" = recovery ] || [ "$mode" = switch ]; then
    # First setup stages in /etc until the final directory is ready.
    settings_parent=/etc
    if [ "$mode" != setup ]; then settings_parent=/etc/arise; fi
    [ "${#config_size}" -le 5 ] && [ "${#token_size}" -le 4 ] &&
        [ "$config_size" -le 65536 ] && [ "$token_size" -le 1024 ] ||
        fail "settings exceed deployment size limits"
    settings_stage=$(mktemp -d "$settings_parent/.arise-deploy.XXXXXXXX")
    receive "$settings_stage/arise.toml" "$config_size"
    receive "$settings_stage/telegram_bot_token" "$token_size"
    [ -s "$settings_stage/arise.toml" ] && [ -s "$settings_stage/telegram_bot_token" ] ||
        fail "configuration or credential is empty"
fi

if [ "$mode" = setup ] || [ "$mode" = update ] || [ "$mode" = update-restart ] || [ "$mode" = switch ]; then
    binary_stage=$(mktemp -d /usr/local/bin/.arise-deploy.XXXXXXXX)
    receive "$binary_stage/arise" "$binary_size"
    [ -s "$binary_stage/arise" ] || fail "executable is empty"
    chmod 0755 "$binary_stage/arise"
fi

if [ "$mode" = setup ] || [ "$migration" = 1 ]; then
    unit_stage=$(mktemp -d /etc/systemd/system/.arise-deploy.XXXXXXXX)
    printf '%s' "$unit_contents" >"$unit_stage/arise.service"
    chmod 0644 "$unit_stage/arise.service"
fi

if [ "$mode" = setup ]; then
    if getent passwd arise >/dev/null || getent group arise >/dev/null; then
        fail "arise account/group already exists; have an administrator review the prior installation"
    fi
    account_attempted=1
    useradd --system --user-group --no-create-home --shell /usr/sbin/nologin arise ||
        fail "could not create dedicated service account"
    chgrp arise "$settings_stage" "$settings_stage/arise.toml"
    chmod 0640 "$settings_stage/arise.toml"
    chmod 0750 "$settings_stage"
    settings_installed=1
    mv -T -- "$settings_stage" /etc/arise
    binary_installed=1
    mv -T -- "$binary_stage/arise" "$binary"
    unit_installed=1
    mv -T -- "$unit_stage/arise.service" "$unit"
    systemctl daemon-reload || fail "could not reload systemd"
    check_unit
    service_attempted=1
    start_service enable --now || fail "could not enable/start arise.service; inspect the journal"
elif [ "$mode" = update ] || [ "$mode" = update-restart ]; then
    if [ "$migration" = 1 ]; then
        cp -p -- "$unit" "$unit_stage/previous"
    else
        cp -p -- "$binary" "$binary_stage/previous"
    fi
    quiesce_retry
    binary_installed=1
    mv -T -- "$binary_stage/arise" "$binary"
    if [ "$migration" = 1 ]; then
        unit_installed=1
        mv -T -- "$unit_stage/arise.service" "$unit"
        systemctl daemon-reload || fail "could not reload systemd"
        check_unit
    fi
    activate_if_needed
else
    manage_grants=0
    if [ "$mode" = recovery ]; then
        manage_grants=1
        grants_stage=$(mktemp -d /etc/sudoers.d/.arise-deploy.XXXXXXXX)
        "$binary" --check-apply "$config" "$settings_stage/arise.toml" --recovery \
            >"$grants_stage/arise-cli" ||
            fail "settings rejected; update older daemons before trying apply"
        chmod 0440 "$grants_stage/arise-cli"
        visudo -cf "$grants_stage/arise-cli" ||
            fail "exact recovery grants failed validation"
        if [ -f "$grants" ]; then cp -p -- "$grants" "$grants_stage/previous"; fi
    elif [ "$mode" = switch ]; then
        manage_grants=1
        grants_stage=$(mktemp -d /etc/sudoers.d/.arise-deploy.XXXXXXXX)
        "$binary_stage/arise" --check-switch "$config" "$settings_stage/arise.toml" \
            >"$grants_stage/arise-cli" ||
            fail "settings rejected; update older daemons before trying switch"
        chmod 0440 "$grants_stage/arise-cli"
        visudo -cf "$grants_stage/arise-cli" ||
            fail "exact recovery grants failed validation"
        if exists "$grants"; then
            regular "$grants" || fail "unsafe CLI-managed sudoers file"
            cmp -s -- "$grants" "$grants_stage/arise-cli" ||
                fail "existing managed sudo grants do not match the switch target; run arise apply --recovery first"
        elif [ -s "$grants_stage/arise-cli" ]; then
            fail "missing managed sudo grants for the switch target; run arise apply --recovery first"
        fi
        cp -p -- "$binary" "$binary_stage/previous" ||
            fail "cannot back up the installed executable"
        if [ -f "$grants" ]; then cp -p -- "$grants" "$grants_stage/previous"; fi
    else
        "$binary" --check-apply "$config" "$settings_stage/arise.toml" ||
            fail "settings rejected; update older daemons before trying apply"
    fi
    chgrp arise "$settings_stage/arise.toml"
    chmod 0640 "$settings_stage/arise.toml"
    cp -p -- "$config" "$settings_stage/previous-config"
    cp -p -- "$token" "$settings_stage/previous-token"
    quiesce_retry
    if [ "$manage_grants" = 1 ]; then
        # A partial recovery or switch must not leave the old grants behind.
        grants_installed=1
        rm -f -- "$grants"
    fi
    if [ "$mode" = switch ]; then
        binary_installed=1
        mv -T -- "$binary_stage/arise" "$binary"
    fi
    settings_installed=1
    mv -T -- "$settings_stage/arise.toml" "$config"
    mv -T -- "$settings_stage/telegram_bot_token" "$token"
    if [ "$manage_grants" = 1 ]; then
        cp -p -- "$grants_stage/arise-cli" "$grants_stage/install"
        mv -T -- "$grants_stage/install" "$grants"
        verify_grants "$grants_stage/arise-cli"
    fi
    activate_if_needed
fi
