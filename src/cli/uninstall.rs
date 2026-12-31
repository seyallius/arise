//! Self-uninstall parsing, purge confirmation and safe removal of operator-local data.

use super::*;

const USAGE: &str = "Usage: arise self-uninstall [--dry-run] [--purge]";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Options {
    pub dry_run: bool,
    pub purge: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Summary {
    pub dry_run: bool,
    pub purge: bool,
    pub local_removed: bool,
}

pub(super) fn parse_options(args: &[String]) -> Result<Options, String> {
    let mut options = Options::default();
    for arg in args {
        match arg.as_str() {
            "--dry-run" => {
                if options.dry_run {
                    return Err(USAGE.into());
                }
                options.dry_run = true;
            }
            "--purge" => {
                if options.purge {
                    return Err(USAGE.into());
                }
                options.purge = true;
            }
            _ => return Err(USAGE.into()),
        }
    }
    Ok(options)
}

pub(super) fn execute_with(
    dir: &Path,
    uid: u32,
    options: Options,
    confirm: &mut dyn FnMut(&str) -> Result<String, String>,
    deploy: &mut dyn FnMut(&str) -> Result<(), String>,
) -> Result<Summary, String> {
    if options.purge && !options.dry_run {
        let prompt = format!(
            "Remove {} and all local settings, tokens and logs? Type yes to confirm: ",
            dir.display()
        );
        let answer = confirm(&prompt)?;
        if !answer.trim().eq_ignore_ascii_case("yes") {
            return Err("self-uninstall cancelled; no changes were made".into());
        }
    }
    let mode = if options.dry_run {
        "uninstall-dry-run"
    } else {
        "uninstall"
    };
    deploy(mode)?;
    if options.dry_run {
        return Ok(Summary {
            dry_run: true,
            purge: options.purge,
            local_removed: false,
        });
    }
    let local_removed = if options.purge {
        remove_operator_dir(dir, uid)?
    } else {
        false
    };
    Ok(Summary {
        dry_run: false,
        purge: options.purge,
        local_removed,
    })
}

pub(super) fn remove_operator_dir(dir: &Path, uid: u32) -> Result<bool, String> {
    let directory = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(_) => {
            return Err(
                "~/.arise was preserved: it must be your own real directory with mode 0700".into(),
            )
        }
    };
    let meta = directory
        .metadata()
        .map_err(|_| "cannot inspect ~/.arise".to_string())?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o7777 != 0o700 {
        return Err("~/.arise was preserved: it must be your own directory with mode 0700".into());
    }
    fs::remove_dir_all(dir)
        .map_err(|_| "~/.arise was preserved: could not remove the directory".to_string())?;
    Ok(true)
}

fn interactive_confirm(prompt: &str) -> Result<String, String> {
    let mut tty = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(|_| "purge requires an interactive terminal; no changes were made".to_string())?;
    tty.write_all(prompt.as_bytes())
        .and_then(|()| tty.write_all(b"\n"))
        .map_err(|_| "could not prompt for purge confirmation".to_string())?;
    let mut reader = BufReader::new(&tty);
    let mut line = String::new();
    let read = reader
        .read_line(&mut line)
        .map_err(|_| "could not read purge confirmation".to_string())?;
    if read == 0 {
        return Err("self-uninstall cancelled; no changes were made".into());
    }
    Ok(line)
}

pub(super) async fn run(args: Vec<String>) -> Result<(), String> {
    let options = parse_options(&args)?;
    let uid = operator_uid()?;
    let dir = operator_dir()?;
    let mut confirm = |prompt: &str| interactive_confirm(prompt);
    let mut deploy = |mode: &str| deployment::deploy_uninstall(mode);
    let summary = execute_with(&dir, uid, options, &mut confirm, &mut deploy)?;
    if summary.dry_run {
        if summary.purge {
            println!(
                "Dry run: {} would be removed only if it is your mode-0700 directory with no symlink.",
                dir.display()
            );
        } else {
            println!("Dry run: ~/.arise would be preserved.");
        }
        println!("Dry run complete; no changes were made.");
    } else if summary.purge {
        if summary.local_removed {
            println!("Removed {}.", dir.display());
        } else {
            println!("{} was not present.", dir.display());
        }
    } else {
        println!("~/.arise was preserved.");
    }
    println!(
        "The user-local CLI executable (for example ~/.cargo/bin/arise from Cargo or cargo-binstall, or a manually downloaded arise) is outside the root deployment and was left in place; remove it separately with `cargo uninstall arise-recovery` when Cargo tracks it, or delete the downloaded copy (see OPERATIONS.md)."
    );
    Ok(())
}
