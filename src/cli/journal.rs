//! Exports the daemon journal into the operator's private directory.

use super::*;

pub(super) async fn export_journal(dir: &Path, uid: u32) -> Result<(), String> {
    let mut command = tokio::process::Command::new("/usr/bin/sudo");
    command.args([
        "--",
        "/usr/bin/journalctl",
        "--unit=arise.service",
        "--lines=1000",
        "--no-pager",
        "--quiet",
    ]);
    export_logs(dir, uid, command).await
}

pub(super) async fn export_logs(
    dir: &Path,
    uid: u32,
    mut command: tokio::process::Command,
) -> Result<(), String> {
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)
        .map_err(|_| "cannot open ~/.arise")?;
    let meta = directory
        .metadata()
        .map_err(|_| "cannot inspect ~/.arise")?;
    if !private_operator_dir(&meta, uid) {
        return Err("~/.arise must be your own directory with mode 0700".into());
    }

    // Keep staging and replacement relative to the directory we validated.
    let dir = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
    let destination = dir.join(SNAPSHOT_FILE);
    match fs::symlink_metadata(&destination) {
        Ok(meta) if meta.is_file() && meta.uid() == uid => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        _ => return Err("~/.arise/arise.log must be your own regular file".into()),
    }

    let snapshot = tokio::time::timeout(Duration::from_secs(60), async {
        let mut child = command
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| "cannot start journal export")?;
        let mut snapshot = Vec::new();
        child
            .stdout
            .take()
            .expect("piped journal stdout")
            .take(MAX_SNAPSHOT + 1)
            .read_to_end(&mut snapshot)
            .await
            .map_err(|_| "cannot read journal export")?;
        if snapshot.len() as u64 > MAX_SNAPSHOT {
            return Err("journal export exceeds 4 MiB");
        }
        if !child.wait().await.is_ok_and(|status| status.success()) {
            return Err("journal export command failed");
        }
        Ok(snapshot)
    })
    .await
    .map_err(|_| "journal export timed out")??;

    let suffix: String = OsRng
        .sample_iter(Alphanumeric)
        .take(16)
        .map(char::from)
        .collect();
    let stage = dir.join(format!(".arise-log.{suffix}"));
    let write_error = |_| "cannot save ~/.arise/arise.log";
    let mut file = create_private_file(&stage).map_err(write_error)?;
    let result = (|| {
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(&snapshot)?;
        file.sync_all()?;
        fs::rename(&stage, &destination)
    })();
    if result.is_err() {
        let _ = fs::remove_file(stage);
    }
    Ok(result.map_err(write_error)?)
}
