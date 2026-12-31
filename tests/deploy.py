#!/usr/bin/env python3
"""Exercise the deployment helper on temporary paths with fake privileged commands."""

import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
UNIT = (ROOT / "packaging/arise.service").read_text()
LEGACY_UNIT = (ROOT / "packaging/arise.service.legacy").read_text()
CONFIG = b"host_label='test'\nallowed_user_id=1\nallowed_chat_id=1\n"
RECOVERY = CONFIG + b"reboot_enabled=true\n"
TOKEN = b"1234:fixture"
GRANT = b"arise ALL=(root) NOPASSWD: /usr/bin/systemctl reboot\n"
LOCK = CONFIG + b"lock_user='desktop'\n"
LOCK_GRANT = b"arise ALL=(root) NOPASSWD: /usr/local/bin/arise --lock-session\n"
APP = CONFIG + b"app_user='desktop'\n[[apps]]\nlabel='Zen'\ndesktop_id='zen.desktop'\n"
APP_GRANT = b"arise ALL=(root) NOPASSWD: /usr/local/bin/arise --launch-app zen.desktop\n"
ONE_SERVICE = CONFIG + b"service_units=['remote.service']\n"
TWO_SERVICES = CONFIG + b"service_units=['remote.service','worker@fallback.service']\n"
REMOTE_GRANT = b"arise ALL=(root) NOPASSWD: /usr/bin/systemctl restart -- remote.service\n"
WORKER_GRANT = b"arise ALL=(root) NOPASSWD: /usr/bin/systemctl restart -- worker@fallback.service\n"
DAEMON = b"""#!/bin/sh
case "$1" in
    --check-apply) emit=0; [ "${4:-}" = --recovery ] && emit=1;;
    --check-switch) emit=1;;
    *) exit 99;;
esac
if [ "$emit" = 1 ] && grep -q '^reboot_enabled=true$' "$3"; then
    echo 'arise ALL=(root) NOPASSWD: /usr/bin/systemctl reboot'
fi
if [ "$emit" = 1 ] && grep -q '^lock_user=' "$3"; then
    echo 'arise ALL=(root) NOPASSWD: /usr/local/bin/arise --lock-session'
fi
if [ "$emit" = 1 ] && grep -q '^app_user=' "$3"; then
    echo 'arise ALL=(root) NOPASSWD: /usr/local/bin/arise --launch-app zen.desktop'
fi
if [ "$emit" = 1 ] && grep -q '^service_units=.*remote\\.service' "$3"; then
    echo 'arise ALL=(root) NOPASSWD: /usr/bin/systemctl restart -- remote.service'
fi
if [ "$emit" = 1 ] && grep -q '^service_units=.*worker@fallback\\.service' "$3"; then
    echo 'arise ALL=(root) NOPASSWD: /usr/bin/systemctl restart -- worker@fallback.service'
fi
"""


class DeployTest(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory(prefix="arise-deploy-test.")
        self.addCleanup(scratch.cleanup)
        self.base = Path(scratch.name)
        for path in ("etc/systemd/system", "etc/sudoers.d", "usr/local/bin", "fake"):
            (self.base / path).mkdir(parents=True)
        for path in self.base.rglob("*"):
            path.chmod(0o755)
        self.mock("getent", """
            if [ "$1" = passwd ] && [ -f "$BASE/account" ]; then
                if [ -f "$BASE/bad-account" ]; then
                    echo arise:x:997:983::/home/arise:/bin/bash
                else
                    echo arise:x:997:983::/home/arise:/usr/sbin/nologin
                fi
                exit 0
            fi
            if [ "$1" = group ] && [ -f "$BASE/group" ]; then
                echo arise:x:983:
                exit 0
            fi
            exit 2
        """)
        self.mock("useradd", 'touch "$BASE/account" "$BASE/group"')
        self.mock("groupadd", 'touch "$BASE/group"')
        self.mock("userdel", '[ ! -f "$BASE/fail-userdel" ] || exit 1; rm -f "$BASE/account"')
        self.mock("groupdel", '[ ! -f "$BASE/fail-groupdel" ] || exit 1; rm -f "$BASE/group"')
        self.mock("chgrp", "exit 0")
        self.mock("chown", "exit 0")
        self.mock("pgrep", """
            [ "$*" = '-u 997' ] || exit 99
            [ ! -f "$BASE/arise-process" ] || { echo 123; exit 0; }
            exit 1
        """)
        self.mock("id", """
            case "$*" in
                -u) echo 0;;
                '-u arise') echo 997;;
                '-g arise'|'-G arise') echo 983;;
                '-gn arise') echo arise;;
                *) exit 99;;
            esac
        """)
        self.mock("systemctl", """
            case "$*" in
                'show --property=ActiveState --property=SubState arise.service')
                    if [ -f "$BASE/transition" ]; then
                        printf 'ActiveState=activating\\nSubState=%s\\n' "$(cat "$BASE/transition")"
                    elif [ -f "$BASE/active" ]; then
                        printf 'ActiveState=active\\nSubState=running\\n'
                    else
                        printf 'ActiveState=inactive\\nSubState=dead\\n'
                    fi;;
                'show --property=FragmentPath --value arise.service')
                    unit="$BASE/etc/systemd/system/arise.service"
                    if [ -f "$unit" ]; then echo "$unit"; fi;;
                'show --property=DropInPaths --value arise.service')
                    if [ -f "$BASE/drop-in" ]; then echo "$BASE/drop-in"; fi;;
                'show --property=NeedDaemonReload --value arise.service')
                    if [ -f "$BASE/needs-reload" ]; then echo yes; else echo no; fi;;
                'daemon-reload')
                    if [ -f "$BASE/fail-reload" ]; then
                        rm "$BASE/fail-reload"; exit 1
                    fi
                    unit="$BASE/etc/systemd/system/arise.service"
                    if [ -f "$unit" ]; then
                        cp "$unit" "$BASE/loaded-unit"
                    else
                        rm -f "$BASE/loaded-unit"
                    fi;;
                'is-enabled --quiet arise.service') [ -f "$BASE/enabled" ];;
                'enable --now arise.service')
                    echo enable >>"$BASE/enables"
                    touch "$BASE/enabled" "$BASE/active"
                    if [ -f "$BASE/fail-enable" ]; then
                        rm "$BASE/fail-enable"; exit 1
                    fi;;
                'enable arise.service')
                    echo enable >>"$BASE/enables"
                    touch "$BASE/enabled";;
                'disable --now arise.service')
                    [ ! -f "$BASE/fail-disable" ] || exit 1
                    echo disable >>"$BASE/disables"
                    rm -f "$BASE/enabled" "$BASE/active";;
                'restart arise.service')
                    echo restart >>"$BASE/restarts"
                    executable=$(sed -n 's/^ExecStart=\\([^ ]*\\).*/\\1/p' "$BASE/loaded-unit")
                    [ -x "$BASE$executable" ] || exit 98
                    echo "$executable" >>"$BASE/restart-executables"
                    if [ -f "$BASE/fail-restart-running" ]; then
                        touch "$BASE/active"; exit 1
                    fi
                    if [ -f "$BASE/fail-restart" ] || [ -f "$BASE/fail-restart-always" ]; then
                        rm -f "$BASE/fail-restart" "$BASE/active"; exit 1
                    fi
                    touch "$BASE/active";;
                'is-active --quiet arise.service') [ -f "$BASE/active" ];;
                'stop arise.service')
                    echo stop >>"$BASE/restarts"
                    [ ! -f "$BASE/fail-stop" ] || exit 1
                    rm -f "$BASE/active" "$BASE/transition";;
                *) exit 99;;
            esac
        """)
        self.mock("visudo", """
            case "$1" in
                -cf)
                    [ -f "$2" ] || exit 1
                    [ ! -f "$BASE/fail-visudo-file" ] || exit 1;;
                -c)
                    [ ! -f "$BASE/fail-visudo" ] || exit 1
                    echo '/etc/sudoers: parsed OK'
                    grants="$BASE/etc/sudoers.d/arise-cli"
                    if [ -f "$grants" ] && [ ! -f "$BASE/ignore-include" ]; then
                        echo "$grants: parsed OK"
                    fi;;
                *) exit 99;;
            esac
        """)
        self.mock("sudo", """
            [ "$*" = '-n -l -U arise' ] || exit 99
            grants="$BASE/etc/sudoers.d/arise-cli"
            baseline="$BASE/unmanaged-grants"
            if [ -f "$BASE/broad-policy" ]; then
                printf 'User arise may run the following commands on test:\\n    (root) NOPASSWD: ALL\\n'
            elif [ -s "$grants" ] || [ -s "$baseline" ]; then
                printf 'User arise may run the following commands on test:\\n'
                if [ -s "$baseline" ]; then cat "$baseline"; fi
                if [ -s "$grants" ]; then sed 's/^arise ALL=/    /' "$grants"; fi
            else
                printf 'User arise is not allowed to run sudo on test.\\n'; exit 1
            fi
        """)
        self.mock("mv", """
            case "$4" in
                "$BASE"/etc/arise/*|"$BASE"/usr/local/bin/arise)
                    [ ! -f "$BASE/transition" ] || exit 98;;
            esac
            if [ -f "$BASE/fail-move" ] && [ "$4" = "$BASE/$(cat "$BASE/fail-move")" ]; then
                rm "$BASE/fail-move"; exit 1
            fi
            if [ -f "$BASE/fail-restore" ] && [ "$4" = "$BASE/$(cat "$BASE/fail-restore")" ]; then
                exit 1
            fi
            exec /usr/bin/mv "$@"
        """)

        script = (ROOT / "packaging/deploy.sh").read_text()
        script = re.sub(r"(?<![\w$])/etc(?=/|[ '\n])", f"{self.base}/etc", script)
        script = re.sub(r"(?<![\w$])/usr/local(?=/|[ '\n])", f"{self.base}/usr/local", script)
        script = script.replace("for dir in / ", f"for dir in {self.base} ")
        script = script.replace(" /usr ", f" {self.base}/usr ")
        script = script.replace("PATH=/usr/sbin:", f"PATH={self.base}/fake:/usr/sbin:")
        script = script.replace('stat -c %u -- "$1")" = 0', f'stat -c %u -- "$1")" = {os.getuid()}')
        self.script = script.replace("= 600:0", f"= 600:{os.getgid()}")

        self.config = self.base / "etc/arise/arise.toml"
        self.token = self.base / "etc/arise/telegram_bot_token"
        self.binary = self.base / "usr/local/bin/arise"
        self.legacy_binary = self.binary.with_name("arised")
        self.unit = self.base / "etc/systemd/system/arise.service"
        self.loaded_unit = self.base / "loaded-unit"
        self.grants = self.base / "etc/sudoers.d/arise-cli"

    def mock(self, name, body):
        path = self.base / "fake" / name
        path.write_text("#!/bin/sh\nset -eu\n" + body + "\n")
        path.chmod(0o755)

    def deploy(self, mode, config=b"", token=b"", binary=b"", success=True):
        fd = os.memfd_create("arise-deploy", os.MFD_CLOEXEC)
        try:
            data = f"{len(config)} {len(token)} {len(binary)}\n".encode() + config + token + binary
            with os.fdopen(os.dup(fd), "wb") as stream:
                stream.write(data)
            result = subprocess.run(
                [
                    "/bin/sh", "-c", self.script, "arise-deploy", mode, UNIT,
                    str(os.getpid()), str(fd), LEGACY_UNIT,
                ],
                env={**os.environ, "SUDO_UID": str(os.getuid()), "BASE": str(self.base)},
                capture_output=True, text=True, timeout=10,
            )
        finally:
            os.close(fd)
        self.assertEqual(result.returncode == 0, success, result.stderr)
        self.stdout = result.stdout
        return result.stderr

    def setup_service(self, success=True):
        return self.deploy("setup", CONFIG, TOKEN, DAEMON, success=success)

    def test_enable_requires_managed_install_and_starts_without_redeploying(self):
        self.assertIn("arise setup", self.deploy("enable", success=False))
        self.setup_service()
        (self.base / "enabled").unlink()
        (self.base / "active").unlink()
        (self.base / "drop-in").touch()
        self.assertIn("drop-in", self.deploy("enable", success=False))
        (self.base / "drop-in").unlink()
        (self.base / "needs-reload").touch()
        self.assertIn("needs reloading", self.deploy("enable", success=False))
        (self.base / "needs-reload").unlink()
        self.assertEqual((self.base / "enables").read_text(), "enable\n")
        self.deploy("enable")
        self.assertEqual((self.base / "enables").read_text(), "enable\nenable\n")
        self.assertTrue((self.base / "enabled").exists())
        self.assertTrue((self.base / "active").exists())
        self.assertFalse((self.base / "restarts").exists())
        self.assertEqual(self.unit.read_text(), UNIT)
        self.assertEqual(self.binary.read_bytes(), DAEMON)
        self.assertEqual(self.config.read_bytes(), CONFIG)
        self.assertEqual(self.token.read_bytes(), TOKEN)

    def test_setup_rolls_back_partial_files_and_enable_then_can_retry(self):
        (self.base / "fail-move").write_text("usr/local/bin/arise")
        self.setup_service(success=False)
        self.assertFalse(self.config.parent.exists())
        self.assertFalse((self.base / "account").exists())
        (self.base / "fail-enable").touch()
        self.setup_service(success=False)
        self.assertFalse((self.base / "enabled").exists())
        self.assertFalse((self.base / "active").exists())
        self.assertFalse(self.binary.exists())
        self.setup_service()
        self.assertEqual(self.token.read_bytes(), TOKEN)
        self.assertTrue((self.base / "enabled").exists())

    def legacy_service(self):
        self.setup_service()
        self.binary.rename(self.legacy_binary)
        self.unit.write_text(LEGACY_UNIT)
        self.loaded_unit.write_text(LEGACY_UNIT)

    def test_migrates_running_legacy_service_preserving_settings(self):
        self.legacy_service()
        legacy_grants = self.grants.with_name("arise")
        legacy_grants.write_bytes(GRANT)
        self.grants.write_bytes(b"")
        self.deploy("update", binary=DAEMON)
        self.assertEqual(self.unit.read_text(), UNIT)
        self.assertEqual(self.loaded_unit.read_text(), UNIT)
        self.assertEqual(self.binary.read_bytes(), DAEMON)
        self.assertEqual(self.legacy_binary.read_bytes(), DAEMON)
        self.assertEqual((self.base / "restart-executables").read_text(), "/usr/local/bin/arise\n")
        self.assertTrue((self.base / "enabled").exists())
        self.assertTrue((self.base / "active").exists())
        self.assertEqual(self.config.read_bytes(), CONFIG)
        self.assertEqual(self.token.read_bytes(), TOKEN)
        self.assertEqual(legacy_grants.read_bytes(), GRANT)
        self.assertEqual(self.grants.read_bytes(), b"")
        self.deploy("apply", CONFIG, TOKEN)

    def test_migrates_stopped_legacy_service_without_enabling_or_starting(self):
        self.legacy_service()
        (self.base / "active").unlink()
        (self.base / "enabled").unlink()
        self.deploy("update", binary=DAEMON)
        self.assertEqual(self.loaded_unit.read_text(), UNIT)
        self.assertFalse((self.base / "active").exists())
        self.assertFalse((self.base / "enabled").exists())
        self.assertFalse((self.base / "restarts").exists())

    def test_migration_rolls_back_reload_and_restart_failures(self):
        self.legacy_service()
        for marker in ("fail-reload", "fail-restart"):
            (self.base / marker).touch()
            self.deploy("update", binary=DAEMON, success=False)
            self.assertEqual(self.unit.read_text(), LEGACY_UNIT)
            self.assertEqual(self.loaded_unit.read_text(), LEGACY_UNIT)
            self.assertFalse(self.binary.exists())
            self.assertEqual(self.legacy_binary.read_bytes(), DAEMON)
            self.assertTrue((self.base / "enabled").exists())
            self.assertTrue((self.base / "active").exists())
        self.assertEqual(
            (self.base / "restart-executables").read_text(),
            "/usr/local/bin/arise\n/usr/local/bin/arised\n",
        )

    def test_migration_rejects_conflicts_and_customizations(self):
        self.legacy_service()
        self.binary.symlink_to("missing")
        failure = self.deploy("update", binary=DAEMON, success=False)
        self.assertIn("destination already exists", failure)
        self.assertTrue(self.binary.is_symlink())
        self.binary.unlink()
        drop_in = self.base / "drop-in"
        drop_in.touch()
        self.assertIn("drop-in", self.deploy("update", binary=DAEMON, success=False))
        drop_in.unlink()
        self.unit.write_text(LEGACY_UNIT + "# local edit\n")
        self.assertIn("custom systemd unit", self.deploy("update", binary=DAEMON, success=False))
        self.assertFalse(self.binary.exists())
        self.assertFalse((self.base / "restarts").exists())

    def test_migration_restores_loaded_legacy_unit_even_if_stop_fails(self):
        self.legacy_service()
        (self.base / "fail-restart-running").touch()
        (self.base / "fail-stop").touch()
        failure = self.deploy("update", binary=DAEMON, success=False)
        self.assertIn("rollback incomplete", failure)
        self.assertIn("could not stop arise.service; retaining", failure)
        self.assertEqual(self.unit.read_text(), LEGACY_UNIT)
        self.assertEqual(self.loaded_unit.read_text(), LEGACY_UNIT)
        self.assertEqual(self.binary.read_bytes(), DAEMON)
        self.assertEqual(self.legacy_binary.read_bytes(), DAEMON)
        self.assertTrue((self.base / "active").exists())
        self.assertTrue((self.base / "enabled").exists())
        self.assertEqual((self.base / "restarts").read_text(), "restart\nstop\n")

    def test_apply_rolls_back_files_and_grants_when_restart_fails(self):
        self.setup_service()
        self.deploy("recovery", RECOVERY, TOKEN)
        (self.base / "fail-restart").touch()
        self.deploy("recovery", CONFIG, b"5678:new", success=False)
        self.assertEqual(self.config.read_bytes(), RECOVERY)
        self.assertEqual(self.token.read_bytes(), TOKEN)
        self.assertEqual(self.grants.read_bytes(), GRANT)
        self.assertTrue((self.base / "active").exists())
        self.deploy("recovery", CONFIG, b"5678:new")
        self.assertEqual(self.grants.read_bytes(), b"")
        self.assertEqual(self.token.read_bytes(), b"5678:new")

    def test_lock_grant_is_installed_restored_on_rollback_and_revoked(self):
        self.setup_service()
        self.deploy("recovery", LOCK, TOKEN)
        self.assertEqual(self.config.read_bytes(), LOCK)
        self.assertEqual(self.grants.read_bytes(), LOCK_GRANT)
        (self.base / "fail-restart").touch()
        self.deploy("recovery", CONFIG, TOKEN, success=False)
        self.assertEqual(self.config.read_bytes(), LOCK)
        self.assertEqual(self.grants.read_bytes(), LOCK_GRANT)
        self.deploy("recovery", CONFIG, TOKEN)
        self.assertEqual(self.config.read_bytes(), CONFIG)
        self.assertEqual(self.grants.read_bytes(), b"")

    def test_app_grant_is_installed_and_revoked(self):
        self.setup_service()
        self.deploy("recovery", APP, TOKEN)
        self.assertEqual(self.config.read_bytes(), APP)
        self.assertEqual(self.grants.read_bytes(), APP_GRANT)
        self.deploy("recovery", CONFIG, TOKEN)
        self.assertEqual(self.config.read_bytes(), CONFIG)
        self.assertEqual(self.grants.read_bytes(), b"")

    def test_service_list_grants_are_installed_restored_and_revoked(self):
        self.setup_service()
        self.deploy("recovery", TWO_SERVICES, TOKEN)
        self.assertEqual(self.grants.read_bytes(), REMOTE_GRANT + WORKER_GRANT)
        (self.base / "fail-restart").touch()
        self.deploy("recovery", ONE_SERVICE, TOKEN, success=False)
        self.assertEqual(self.config.read_bytes(), TWO_SERVICES)
        self.assertEqual(self.grants.read_bytes(), REMOTE_GRANT + WORKER_GRANT)
        self.deploy("recovery", ONE_SERVICE, TOKEN)
        self.assertEqual(self.grants.read_bytes(), REMOTE_GRANT)
        self.deploy("recovery", CONFIG, TOKEN)
        self.assertEqual(self.grants.read_bytes(), b"")

    def test_switch_installs_binary_config_token_and_keeps_grants(self):
        self.setup_service()
        self.deploy("recovery", RECOVERY, TOKEN)
        restarts_before = (self.base / "restarts").read_text().count("restart\n")
        switched = (
            b"host_label='test'\nallowed_user_id=2\nallowed_chat_id=2\n"
            b"telegram_api_url='https://new.example.com'\nreboot_enabled=true\n"
        )
        upgraded = DAEMON + b"\n# switched executable\n"
        self.deploy("switch", switched, b"5678:new", upgraded)
        self.assertEqual(self.binary.read_bytes(), upgraded)
        self.assertEqual(self.config.read_bytes(), switched)
        self.assertEqual(self.token.read_bytes(), b"5678:new")
        self.assertEqual(self.grants.read_bytes(), GRANT)
        self.assertTrue((self.base / "active").exists())
        self.assertTrue(
            (self.base / "restarts").read_text().count("restart\n") > restarts_before
        )
        self.assertEqual(
            (self.base / "restart-executables").read_text().splitlines()[-1],
            "/usr/local/bin/arise",
        )

    def test_switch_rolls_back_binary_config_token_and_grants_when_restart_fails(self):
        self.setup_service()
        self.deploy("recovery", RECOVERY, TOKEN)
        upgraded = DAEMON + b"\n# switch attempt\n"
        (self.base / "fail-restart").touch()
        switched = RECOVERY.replace(b"allowed_user_id=1", b"allowed_user_id=2")
        self.deploy(
            "switch",
            switched,
            b"5678:new",
            upgraded,
            success=False,
        )
        self.assertEqual(self.binary.read_bytes(), DAEMON)
        self.assertEqual(self.config.read_bytes(), RECOVERY)
        self.assertEqual(self.token.read_bytes(), TOKEN)
        self.assertEqual(self.grants.read_bytes(), GRANT)
        self.assertTrue((self.base / "active").exists())

    def test_switch_rejects_mismatched_or_missing_managed_grants(self):
        self.setup_service()
        self.deploy("recovery", RECOVERY, TOKEN)
        switched = RECOVERY.replace(b"allowed_user_id=1", b"allowed_user_id=2")
        self.grants.chmod(0o640)
        self.grants.write_bytes(b"arise ALL=(root) NOPASSWD: /usr/bin/systemctl reboot\n# wrong\n")
        error = self.deploy(
            "switch", switched, b"5678:new", DAEMON + b"\n# switch\n", success=False
        )
        self.assertIn("do not match the switch target", error)
        self.assertEqual(self.binary.read_bytes(), DAEMON)
        self.assertEqual(self.config.read_bytes(), RECOVERY)
        self.assertEqual(self.token.read_bytes(), TOKEN)
        self.grants.unlink()
        error = self.deploy(
            "switch", switched, b"5678:new", DAEMON + b"\n# switch\n", success=False
        )
        self.assertIn("missing managed sudo grants", error)
        self.assertEqual(self.config.read_bytes(), RECOVERY)
        self.assertEqual(self.token.read_bytes(), TOKEN)
        self.assertFalse(self.grants.exists())

    def test_verify_grants_allows_unmanaged_host_grants_for_empty_and_nonempty_expected(self):
        self.setup_service()
        baseline = self.base / "unmanaged-grants"
        baseline.write_text("    (root) NOPASSWD: /usr/bin/mintupdate\n")
        # Empty expected grants with an unrelated host grant and no managed file yet.
        self.deploy("switch", CONFIG, b"5678:new", DAEMON)
        self.assertEqual(self.grants.read_bytes(), b"")
        self.assertEqual(self.token.read_bytes(), b"5678:new")
        # Non-empty expected grants still allow the unrelated host grant.
        self.deploy("recovery", RECOVERY, b"6789:next")
        self.assertEqual(self.grants.read_bytes(), GRANT)
        switched = RECOVERY.replace(b"allowed_user_id=1", b"allowed_user_id=2")
        self.deploy("switch", switched, b"7890:last", DAEMON)
        self.assertEqual(self.grants.read_bytes(), GRANT)
        self.assertEqual(self.token.read_bytes(), b"7890:last")
        self.assertTrue(baseline.exists())

    def test_requires_loaded_exact_sudo_policy_and_restores_partial_apply(self):
        self.setup_service()
        marker = self.base / "ignore-include"
        marker.touch()
        self.assertIn("does not include", self.deploy("recovery", RECOVERY, TOKEN, success=False))
        marker.unlink()
        marker = self.base / "broad-policy"
        marker.touch()
        self.assertIn("differ from", self.deploy("recovery", RECOVERY, TOKEN, success=False))
        marker.unlink()
        (self.base / "fail-move").write_text("etc/arise/telegram_bot_token")
        self.deploy("recovery", RECOVERY, b"5678:new", success=False)
        self.assertFalse(self.grants.exists())
        self.assertEqual(self.config.read_bytes(), CONFIG)
        self.assertEqual(self.token.read_bytes(), TOKEN)

    def test_update_rolls_back_and_never_implicitly_starts_a_stopped_service(self):
        self.setup_service()
        (self.base / "fail-restart").touch()
        self.deploy("update", binary=DAEMON + b"\n# upgrade\n", success=False)
        self.assertEqual(self.binary.read_bytes(), DAEMON)
        self.assertTrue((self.base / "active").exists())
        marker = self.base / "fail-restart-always"
        marker.touch()
        output = self.deploy("update", binary=DAEMON + b"\n# upgrade\n", success=False)
        self.assertIn("arise update --restart", output)
        self.assertEqual(self.binary.read_bytes(), DAEMON)
        self.assertFalse((self.base / "active").exists())
        marker.unlink()
        self.deploy("update", binary=DAEMON + b"\n# upgrade\n")
        self.assertFalse((self.base / "active").exists())
        self.deploy("update-restart", binary=DAEMON + b"\n# upgrade\n")
        self.assertTrue((self.base / "active").exists())
        self.assertEqual(self.config.read_bytes(), CONFIG)

    def test_scheduled_restart_is_quiesced_then_resumed_for_repairs(self):
        self.setup_service()
        active = self.base / "active"
        transition = self.base / "transition"
        events = self.base / "restarts"
        active.unlink()
        transition.write_text("auto-restart")
        (self.base / "fail-restart").touch()
        self.deploy("apply", CONFIG, b"5678:new", success=False)
        self.assertEqual(events.read_text(), "stop\nrestart\nrestart\n")
        self.assertEqual(self.token.read_bytes(), TOKEN)
        self.assertTrue(active.exists())
        active.unlink()
        transition.write_text("auto-restart")
        self.deploy("apply", CONFIG, b"5678:new")
        self.assertEqual(self.token.read_bytes(), b"5678:new")
        self.assertIn("arise.service started.", self.stdout)
        active.unlink()
        transition.write_text("auto-restart-queued")
        self.deploy("update-restart", binary=DAEMON + b"\n# upgrade\n")
        self.assertTrue(active.exists())

    def test_unrelated_transition_is_rejected_and_stopped_apply_reports_no_start(self):
        self.setup_service()
        (self.base / "active").unlink()
        transition = self.base / "transition"
        transition.write_text("start")
        error = self.deploy("update-restart", binary=DAEMON + b"\n# upgrade\n", success=False)
        self.assertIn("unexpected service state (activating/start)", error)
        self.assertEqual(self.binary.read_bytes(), DAEMON)
        self.assertFalse((self.base / "restarts").exists())
        transition.unlink()
        self.deploy("apply", CONFIG, b"5678:new")
        self.assertIn("was stopped and was not started", self.stdout)
        self.assertFalse((self.base / "active").exists())

    def uninstall_artifacts(self):
        return [
            self.unit,
            self.binary,
            self.legacy_binary,
            self.config,
            self.token,
            self.grants,
            self.grants.with_name("arise"),
            self.base / "account",
            self.base / "group",
        ]

    def test_uninstall_removes_managed_system_installation_and_preserves_unexpected_files(self):
        self.setup_service()
        self.deploy("recovery", RECOVERY, TOKEN)
        unexpected = self.config.parent / "operator-notes"
        unexpected.write_text("keep\n")
        self.deploy("uninstall")
        self.assertIn("arise.service stopped and disabled", self.stdout)
        self.assertIn("unexpected files remain", self.stdout)
        self.assertIn(str(unexpected), self.stdout)
        self.assertIn("Removed the managed arise system installation", self.stdout)
        self.assertFalse(self.unit.exists())
        self.assertFalse(self.binary.exists())
        self.assertFalse(self.config.exists())
        self.assertFalse(self.token.exists())
        self.assertFalse(self.grants.exists())
        self.assertTrue(unexpected.exists())
        self.assertTrue(self.config.parent.is_dir())
        self.assertFalse((self.base / "account").exists())
        self.assertFalse((self.base / "group").exists())
        self.assertFalse((self.base / "active").exists())
        self.assertFalse((self.base / "enabled").exists())
        self.assertFalse(self.loaded_unit.exists())
        self.assertEqual((self.base / "disables").read_text(), "disable\n")
        self.assertFalse(list(self.base.rglob(".arise-deploy.*")))

    def test_uninstall_dry_run_plans_without_modifying_anything(self):
        self.setup_service()
        self.deploy("recovery", RECOVERY, TOKEN)
        before = {path: path.read_bytes() if path.is_file() else path.exists()
                  for path in self.uninstall_artifacts()}
        restarts_before = (self.base / "restarts").read_bytes()
        self.deploy("uninstall-dry-run")
        for text in (
            "no changes will be made",
            "would run: systemctl disable --now arise.service",
            "would remove: " + str(self.unit),
            "would run: systemctl daemon-reload",
            "would remove: " + str(self.binary),
            "would remove: " + str(self.grants),
            "would remove: " + str(self.config),
            "would remove: " + str(self.token),
            "/etc/arise (when empty)",
            "would run: visudo -c",
            "would check no running processes for arise with: pgrep -u 997",
            "would remove dedicated account and group: arise",
        ):
            self.assertIn(text, self.stdout)
        for path, value in before.items():
            if isinstance(value, bytes):
                self.assertEqual(path.read_bytes(), value)
            else:
                self.assertEqual(path.exists(), value)
        self.assertTrue(self.unit.exists() and self.binary.exists())
        self.assertTrue((self.base / "active").exists())
        self.assertTrue((self.base / "enabled").exists())
        self.assertFalse((self.base / "disables").exists())
        self.assertEqual((self.base / "restarts").read_bytes(), restarts_before)
        self.assertFalse(list(self.base.rglob(".arise-deploy.*")))

    def test_uninstall_dry_run_lists_unexpected_config_and_legacy_leftovers(self):
        self.setup_service()
        unexpected = self.config.parent / ".operator-notes"
        unexpected.write_text("keep\n")
        self.legacy_binary.symlink_to("missing")
        self.deploy("uninstall-dry-run")
        self.assertIn("would leave in place:", self.stdout)
        self.assertIn(str(unexpected), self.stdout)
        self.assertIn(str(self.config.parent) + " (unexpected files remain)", self.stdout)
        self.assertIn(
            "would leave in place: " + str(self.legacy_binary) + " (not a trusted regular executable)",
            self.stdout,
        )
        self.assertTrue(unexpected.exists())
        self.assertTrue(self.legacy_binary.is_symlink())
        self.assertTrue((self.base / "active").exists())
        self.assertFalse((self.base / "disables").exists())

    def test_uninstall_refuses_custom_unit_dropins_and_partial_installs(self):
        self.setup_service()
        self.unit.write_text(UNIT + "# local edit\n")
        self.assertIn("custom systemd unit", self.deploy("uninstall", success=False))
        self.assertIn("custom systemd unit", self.deploy("uninstall-dry-run", success=False))
        self.assertEqual(self.binary.read_bytes(), DAEMON)
        self.assertTrue((self.base / "active").exists())
        self.unit.write_text(UNIT)
        drop_in = self.base / "drop-in"
        drop_in.touch()
        self.assertIn("drop-in", self.deploy("uninstall", success=False))
        self.assertIn("drop-in", self.deploy("uninstall-dry-run", success=False))
        drop_in.unlink()
        self.token.unlink()
        self.assertIn("partial installation", self.deploy("uninstall", success=False))
        self.assertIn("partial installation", self.deploy("uninstall-dry-run", success=False))
        self.assertTrue(self.unit.exists() and self.binary.exists())
        self.assertTrue((self.base / "account").exists())
        self.assertTrue((self.base / "active").exists())
        self.assertFalse((self.base / "disables").exists())

    def test_uninstall_legacy_install_and_migrated_leftover_are_removed(self):
        self.legacy_service()
        legacy_grants = self.grants.with_name("arise")
        legacy_grants.write_bytes(GRANT)
        legacy_grants.chmod(0o440)
        self.deploy("uninstall")
        self.assertFalse(self.unit.exists())
        self.assertFalse(self.legacy_binary.exists())
        self.assertFalse(self.config.exists())
        self.assertFalse(self.token.exists())
        self.assertFalse(legacy_grants.exists())
        self.assertFalse((self.base / "account").exists())
        self.assertFalse((self.base / "group").exists())
        self.assertFalse(self.config.parent.exists())

        self.setup_service()
        self.deploy("recovery", RECOVERY, TOKEN)
        self.legacy_binary.write_bytes(DAEMON)
        self.legacy_binary.chmod(0o755)
        legacy_grants.write_bytes(GRANT)
        legacy_grants.chmod(0o440)
        self.deploy("uninstall")
        self.assertFalse(self.binary.exists())
        self.assertFalse(self.legacy_binary.exists())
        self.assertFalse(self.grants.exists())
        self.assertFalse(legacy_grants.exists())
        self.assertFalse((self.base / "account").exists())

    def test_uninstall_leaves_untrusted_legacy_executable_and_reports_it(self):
        self.setup_service()
        self.legacy_binary.symlink_to("missing")
        self.deploy("uninstall")
        self.assertTrue(self.legacy_binary.is_symlink())
        self.assertIn("left", self.stdout)
        self.assertIn("arised", self.stdout)
        self.assertFalse(self.binary.exists())
        self.assertFalse((self.base / "account").exists())

    def test_uninstall_rolls_back_files_and_service_on_reload_or_visudo_failure(self):
        self.setup_service()
        self.deploy("recovery", RECOVERY, TOKEN)
        for marker, expected in (("fail-reload", "reload"), ("fail-visudo", "visudo")):
            (self.base / marker).touch()
            error = self.deploy("uninstall", success=False)
            self.assertIn(expected, error)
            self.assertEqual(self.unit.read_text(), UNIT)
            self.assertEqual(self.loaded_unit.read_text(), UNIT)
            self.assertEqual(self.binary.read_bytes(), DAEMON)
            self.assertEqual(self.config.read_bytes(), RECOVERY)
            self.assertEqual(self.token.read_bytes(), TOKEN)
            self.assertEqual(self.grants.read_bytes(), GRANT)
            self.assertTrue((self.base / "active").exists())
            self.assertTrue((self.base / "enabled").exists())
            self.assertTrue((self.base / "account").exists())
            self.assertTrue((self.base / "group").exists())
            if marker == "fail-visudo":
                (self.base / marker).unlink()

    def test_uninstall_reports_incomplete_rollback_and_retains_staging(self):
        self.setup_service()
        (self.base / "fail-restore").write_text("etc/systemd/system/arise.service")
        (self.base / "fail-reload").touch()
        error = self.deploy("uninstall", success=False)
        self.assertIn("rollback incomplete", error)
        self.assertIn("retained staging directory", error)
        self.assertTrue((self.base / "account").exists())
        self.assertTrue(any(self.base.rglob(".arise-deploy.*")))

    def test_uninstall_process_and_account_guards_refuse_account_removal(self):
        self.setup_service()
        (self.base / "arise-process").touch()
        error = self.deploy("uninstall", success=False)
        self.assertIn("running processes", error)
        self.assertTrue((self.base / "account").exists())
        self.assertTrue((self.base / "group").exists())
        self.assertEqual(self.unit.read_text(), UNIT)
        self.assertEqual(self.binary.read_bytes(), DAEMON)
        self.assertEqual(self.config.read_bytes(), CONFIG)
        self.assertEqual(self.token.read_bytes(), TOKEN)
        self.assertTrue((self.base / "active").exists())
        self.assertTrue((self.base / "enabled").exists())
        (self.base / "arise-process").unlink()
        (self.base / "bad-account").touch()
        error = self.deploy("uninstall", success=False)
        self.assertIn("/usr/sbin/nologin", error)
        self.assertTrue((self.base / "account").exists())
        self.assertEqual(self.binary.read_bytes(), DAEMON)
        self.assertTrue((self.base / "active").exists())

    def test_uninstall_rejects_transitional_service_states(self):
        self.setup_service()
        (self.base / "transition").write_text("start")
        error = self.deploy("uninstall", success=False)
        self.assertIn("unexpected service state (activating/start)", error)
        self.assertEqual(self.unit.read_text(), UNIT)
        self.assertEqual(self.binary.read_bytes(), DAEMON)
        self.assertTrue((self.base / "account").exists())
        self.assertTrue((self.base / "active").exists())
        self.assertFalse((self.base / "disables").exists())
        (self.base / "transition").write_text("auto-restart")
        error = self.deploy("uninstall", success=False)
        self.assertIn("transitioning", error)
        self.assertFalse((self.base / "disables").exists())
        self.assertTrue((self.base / "active").exists())

    def test_uninstall_rolls_back_when_account_removal_fails(self):
        self.setup_service()
        self.deploy("recovery", RECOVERY, TOKEN)
        for marker in ("fail-userdel", "fail-groupdel"):
            (self.base / marker).touch()
            error = self.deploy("uninstall", success=False)
            self.assertIn("could not remove", error)
            self.assertEqual(self.unit.read_text(), UNIT)
            self.assertEqual(self.loaded_unit.read_text(), UNIT)
            self.assertEqual(self.binary.read_bytes(), DAEMON)
            self.assertEqual(self.config.read_bytes(), RECOVERY)
            self.assertEqual(self.token.read_bytes(), TOKEN)
            self.assertEqual(self.grants.read_bytes(), GRANT)
            self.assertTrue((self.base / "active").exists())
            self.assertTrue((self.base / "enabled").exists())
            self.assertTrue((self.base / "account").exists())
            self.assertTrue((self.base / "group").exists())
            self.assertFalse(list(self.base.rglob(".arise-deploy.*")))
            (self.base / marker).unlink()

    def test_uninstall_refuses_unsafe_managed_files_and_disable_failure(self):
        self.setup_service()
        self.deploy("recovery", RECOVERY, TOKEN)
        self.grants.unlink()
        self.grants.symlink_to("missing")
        for mode in ("uninstall", "uninstall-dry-run"):
            error = self.deploy(mode, success=False)
            self.assertIn("unsafe CLI-managed sudoers file", error)
        self.assertTrue((self.base / "active").exists())
        self.assertFalse((self.base / "disables").exists())
        self.grants.unlink()
        self.grants.write_bytes(GRANT)
        self.grants.chmod(0o440)
        (self.base / "fail-disable").touch()
        error = self.deploy("uninstall", success=False)
        self.assertIn("could not stop and disable", error)
        self.assertEqual(self.unit.read_text(), UNIT)
        self.assertEqual(self.binary.read_bytes(), DAEMON)
        self.assertTrue((self.base / "active").exists())
        self.assertTrue((self.base / "enabled").exists())

    def test_installer_finds_cli_on_path_or_at_a_custom_location(self):
        self.mock("arise", 'printf "on PATH: %s\\n" "$*"')
        self.mock("custom-arise", 'printf "explicit: %s\\n" "$*"')
        cargo = self.base / "cargo"
        (cargo / "bin").mkdir(parents=True)
        (cargo / "bin/arise").symlink_to(self.base / "fake/custom-arise")
        command = ["/bin/sh", ROOT / "packaging/install.sh", "update", "--restart"]
        env = {"HOME": str(self.base), "PATH": f"{self.base}/fake:/usr/bin"}
        if os.getuid() == 0:
            result = subprocess.run(command, env=env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 1)
            self.assertIn("regular user", result.stderr)
            return
        self.assertEqual(subprocess.check_output(command, env=env, text=True), "on PATH: update --restart\n")
        for override in (
            {"CARGO_INSTALL_ROOT": str(cargo)},
            {"CARGO_HOME": str(cargo)},
            {"ARISE_CLI": str(self.base / "fake/custom-arise")},
        ):
            self.assertEqual(
                subprocess.check_output(command, env={**env, **override}, text=True),
                "explicit: update --restart\n",
            )
        wrapper = self.base / "install.sh"
        wrapper.write_text(
            (ROOT / "packaging/install.sh").read_text().replace(
                "/usr/local/bin/arise", str(self.base / "fake/arise"),
            )
        )
        default_cargo = self.base / ".cargo"
        default_cargo.symlink_to(cargo, target_is_directory=True)
        wrapped = ["/bin/sh", wrapper, "update"]
        installed_dir = self.base / "fake"
        later_dir = self.base / "later cli"
        later_dir.mkdir()
        self.mock("later-arise", 'printf "later on PATH: %s\\n" "$*"')
        (later_dir / "arise").symlink_to(installed_dir / "later-arise")
        for path, cwd in (
            (f"{installed_dir}:{later_dir}:/usr/bin", self.base),
            (f"{installed_dir}:later cli:/usr/bin", self.base),
            (f"{installed_dir}:", later_dir),
        ):
            self.assertEqual(
                subprocess.check_output(wrapped, env={**env, "PATH": path}, cwd=cwd, text=True),
                "later on PATH: update\n",
            )
        self.assertEqual(
            subprocess.check_output(wrapped, env=env, text=True),
            "explicit: update\n",
        )
        self.assertEqual(
            subprocess.check_output(
                wrapped, env={**env, "ARISE_CLI": str(installed_dir / "arise")}, text=True,
            ),
            "on PATH: update\n",
        )


if __name__ == "__main__":
    unittest.main()
