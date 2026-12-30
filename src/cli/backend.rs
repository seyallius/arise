//! Operator-side backend profiles, legacy migration and one-command switching.

use super::*;
use crate::config::{normalize_api_url, Profile, DEFAULT_API_URL};
use std::collections::BTreeSet;

pub(super) const BACKENDS_DIR: &str = "backends";
pub(super) const ACTIVE_FILE: &str = "active_backend";
const PROFILE_EXT: &str = "toml";
const PROFILE_TOKEN_EXT: &str = "token";
const MAX_PROFILE_NAME: usize = 64;

/// Profile names are literal lowercase ASCII names with no path components.
pub(super) fn valid_profile_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_PROFILE_NAME
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn check_name(name: &str) -> Result<(), String> {
    if valid_profile_name(name) {
        Ok(())
    } else {
        Err("backend profile name must be 1-64 lowercase letters, digits, _ or -".into())
    }
}

fn ensure_operator_dir(uid: u32) -> Result<PathBuf, String> {
    let dir = operator_dir()?;
    match fs::symlink_metadata(&dir) {
        Ok(meta) if private_operator_dir(&meta, uid) => Ok(dir),
        Ok(_) => Err("~/.arise must be your own directory with mode 0700".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            DirBuilder::new().mode(0o700).create(&dir).map_err(|_| {
                "cannot create ~/.arise; create it yourself with mode 0700".to_owned()
            })?;
            let meta = fs::symlink_metadata(&dir).map_err(|_| "cannot inspect ~/.arise")?;
            if private_operator_dir(&meta, uid) {
                Ok(dir)
            } else {
                Err("~/.arise must be your own directory with mode 0700".into())
            }
        }
        Err(_) => Err("cannot open ~/.arise".into()),
    }
}

fn existing_operator_dir(uid: u32) -> Result<Option<PathBuf>, String> {
    let dir = operator_dir()?;
    match fs::symlink_metadata(&dir) {
        Ok(meta) if private_operator_dir(&meta, uid) => Ok(Some(dir)),
        Ok(_) => Err("~/.arise must be your own directory with mode 0700".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("cannot open ~/.arise".into()),
    }
}

fn ensure_backends_dir(dir: &Path, uid: u32) -> Result<PathBuf, String> {
    let backends = dir.join(BACKENDS_DIR);
    match fs::symlink_metadata(&backends) {
        Ok(meta) if private_operator_dir(&meta, uid) => Ok(backends),
        Ok(_) => Err("~/.arise/backends must be your own directory with mode 0700".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            DirBuilder::new()
                .mode(0o700)
                .create(&backends)
                .map_err(|_| "cannot create ~/.arise/backends")?;
            let meta =
                fs::symlink_metadata(&backends).map_err(|_| "cannot inspect ~/.arise/backends")?;
            if private_operator_dir(&meta, uid) {
                Ok(backends)
            } else {
                Err("~/.arise/backends must be your own directory with mode 0700".into())
            }
        }
        Err(_) => Err("cannot open ~/.arise/backends".into()),
    }
}

fn profile_path(backends: &Path, name: &str, ext: &str) -> PathBuf {
    backends.join(format!("{name}.{ext}"))
}

fn read_backend_file(path: &Path, uid: u32, limit: u64) -> Result<String, String> {
    let display = format!(
        "~/.arise/{BACKENDS_DIR}/{}",
        path.file_name().unwrap_or_default().to_string_lossy()
    );
    local_file_named(path, uid, limit, &display)
}

fn write_new(path: &Path, text: &str) -> Result<(), String> {
    let mut file = create_private_file(path).map_err(|_| "cannot create backend profile file")?;
    if file.write_all(text.as_bytes()).is_err() || file.sync_all().is_err() {
        let _ = fs::remove_file(path);
        return Err("cannot write backend profile file".into());
    }
    Ok(())
}

fn save_new_profile(
    backends: &Path,
    _uid: u32,
    name: &str,
    profile: &Profile,
    token: &str,
) -> Result<(), String> {
    let profile_file = profile_path(backends, name, PROFILE_EXT);
    let token_file = profile_path(backends, name, PROFILE_TOKEN_EXT);
    for path in [&profile_file, &token_file] {
        if fs::symlink_metadata(path).is_ok() {
            return Err(format!("backend profile `{name}` already exists"));
        }
    }
    write_new(&profile_file, &profile.render())?;
    if let Err(error) = write_new(&token_file, token) {
        let _ = fs::remove_file(&profile_file);
        return Err(error);
    }
    Ok(())
}

fn read_active(dir: &Path, uid: u32) -> Result<Option<String>, String> {
    let path = dir.join(ACTIVE_FILE);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("cannot open ~/.arise/active_backend".into()),
        Ok(_) => {
            let text = local_file_named(&path, uid, 128, "~/.arise/active_backend")?;
            let name = text.trim();
            if !valid_profile_name(name) {
                return Err("~/.arise/active_backend contains an invalid profile name".into());
            }
            Ok(Some(name.to_owned()))
        }
    }
}

fn replace_private_file(dir: &Path, uid: u32, name: &str, content: &str) -> Result<(), String> {
    let meta = fs::symlink_metadata(dir).map_err(|_| "cannot open ~/.arise")?;
    if !private_operator_dir(&meta, uid) {
        return Err("~/.arise must be your own directory with mode 0700".into());
    }
    let suffix: String = OsRng
        .sample_iter(Alphanumeric)
        .take(16)
        .map(char::from)
        .collect();
    let temp = dir.join(format!(".{name}.tmp.{suffix}"));
    let mut file = create_private_file(&temp).map_err(|_| "cannot stage private operator file")?;
    let write = (|| -> io::Result<()> {
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temp, dir.join(name))?;
        File::open(dir)?.sync_all()
    })();
    if write.is_err() {
        let _ = fs::remove_file(&temp);
        return Err("cannot update private operator file".into());
    }
    Ok(())
}

fn write_active(dir: &Path, uid: u32, name: &str) -> Result<(), String> {
    check_name(name)?;
    replace_private_file(dir, uid, ACTIVE_FILE, &format!("{name}\n"))
}

fn profiles_present(backends: &Path, uid: u32) -> Result<bool, String> {
    match fs::symlink_metadata(backends) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err("cannot open ~/.arise/backends".into()),
        Ok(meta) if !private_operator_dir(&meta, uid) => {
            Err("~/.arise/backends must be your own directory with mode 0700".into())
        }
        Ok(_) => {
            let entries = fs::read_dir(backends).map_err(|_| "cannot read ~/.arise/backends")?;
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(name) = name.to_str() else { continue };
                if let Some(stem) = name.strip_suffix(&format!(".{PROFILE_EXT}")) {
                    if valid_profile_name(stem) {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        }
    }
}

/// Copies an existing operator config and token into the `telegram` profile once.
pub(super) fn ensure_migrated(dir: &Path, uid: u32) -> Result<(), String> {
    let backends = dir.join(BACKENDS_DIR);
    if profiles_present(&backends, uid)? {
        return Ok(());
    }
    let legacy_config = dir.join(CONFIG_FILE);
    let legacy_token = dir.join(TOKEN_FILE);
    let config_exists = fs::symlink_metadata(&legacy_config).is_ok();
    let token_exists = fs::symlink_metadata(&legacy_token).is_ok();
    if !config_exists && !token_exists {
        return Ok(());
    }
    if !config_exists || !token_exists {
        return Err("cannot migrate legacy backend: both ~/.arise/arise.toml and ~/.arise/telegram_bot_token are required".into());
    }
    let config_text = local_file(&legacy_config, uid, MAX_CONFIG)?;
    let token_text = local_file(&legacy_token, uid, MAX_TOKEN)?;
    let config = Config::parse(&config_text).map_err(|_| "invalid ~/.arise/arise.toml")?;
    BotToken::new(&token_text)?;
    let profile = Profile::from_config(&config);
    let backends = ensure_backends_dir(dir, uid)?;
    save_new_profile(&backends, uid, "telegram", &profile, &token_text)?;
    write_active(dir, uid, "telegram")?;
    Ok(())
}

fn profile_names(backends: &Path) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    match fs::symlink_metadata(backends) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(names),
        Err(_) => return Err("cannot open ~/.arise/backends".into()),
        Ok(_) => {}
    }
    let entries = fs::read_dir(backends).map_err(|_| "cannot read ~/.arise/backends")?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some(stem) = name.strip_suffix(&format!(".{PROFILE_EXT}")) {
            if valid_profile_name(stem) {
                names.insert(stem.to_owned());
            }
        }
    }
    Ok(names)
}

pub(super) fn list(uid: u32) -> Result<(), String> {
    let Some(dir) = existing_operator_dir(uid)? else {
        println!("No backend profiles.");
        return Ok(());
    };
    ensure_migrated(&dir, uid)?;
    let backends = dir.join(BACKENDS_DIR);
    let names = profile_names(&backends)?;
    if names.is_empty() {
        println!("No backend profiles.");
        return Ok(());
    }
    let active = read_active(&dir, uid)?;
    for name in names {
        if active.as_deref() == Some(name.as_str()) {
            println!("* {name} (active)");
        } else {
            println!("  {name}");
        }
    }
    Ok(())
}

pub(super) async fn add(uid: u32, name: &str, api_url: Option<&str>) -> Result<(), String> {
    check_name(name)?;
    let effective_url = normalize_api_url(api_url.unwrap_or(DEFAULT_API_URL))?;
    let dir = ensure_operator_dir(uid)?;
    ensure_migrated(&dir, uid)?;
    let backends = ensure_backends_dir(&dir, uid)?;
    for ext in [PROFILE_EXT, PROFILE_TOKEN_EXT] {
        if fs::symlink_metadata(profile_path(&backends, name, ext)).is_ok() {
            return Err(format!("backend profile `{name}` already exists"));
        }
    }
    let token = hidden_token()?;
    let transport =
        HttpTransport::new(BotToken::new(&token)?, Some(&effective_url)).map_err(String::from)?;
    let (user, chat) = tokio::time::timeout(PAIR_TIMEOUT, pair(&transport))
        .await
        .map_err(|_| "pairing expired; run arise backend add again")??;
    let profile = Profile {
        telegram_api_url: effective_url,
        allowed_user_id: user,
        allowed_chat_id: chat,
    };
    save_new_profile(&backends, uid, name, &profile, &token)?;
    if read_active(&dir, uid)?.is_none() {
        write_active(&dir, uid, name)?;
    }
    println!("Added backend profile `{name}`.");
    Ok(())
}

fn load_profile(backends: &Path, uid: u32, name: &str) -> Result<(Profile, String), String> {
    check_name(name)?;
    let profile_text =
        read_backend_file(&profile_path(backends, name, PROFILE_EXT), uid, MAX_CONFIG)?;
    let profile = Profile::parse(&profile_text)
        .map_err(|_| format!("backend profile `{name}` is invalid"))?;
    let token = read_backend_file(
        &profile_path(backends, name, PROFILE_TOKEN_EXT),
        uid,
        MAX_TOKEN,
    )?;
    BotToken::new(&token)?;
    Ok((profile, token))
}

/// Replaces only the backend fields in valid TOML while preserving the rest verbatim.
pub(super) fn compose_switch_config(current: &str, profile: &Profile) -> Result<String, String> {
    Config::parse(current).map_err(|_| "invalid ~/.arise/arise.toml")?;
    let url = toml::Value::String(profile.telegram_api_url.clone()).to_string();
    let replacements = [
        ("telegram_api_url", url),
        ("allowed_user_id", profile.allowed_user_id.to_string()),
        ("allowed_chat_id", profile.allowed_chat_id.to_string()),
    ];
    let mut lines: Vec<String> = current.split_inclusive('\n').map(str::to_owned).collect();
    let table_start = lines
        .iter()
        .position(|line| line.trim_start().starts_with('['))
        .unwrap_or(lines.len());
    let mut found = [false; 3];
    for line in &mut lines[..table_start] {
        let replacement = {
            let trimmed = line.trim_start();
            if trimmed.starts_with('#') {
                None
            } else {
                replacements
                    .iter()
                    .enumerate()
                    .find_map(|(index, (key, value))| {
                        let rest = trimmed.strip_prefix(key)?;
                        (rest
                            .bytes()
                            .next()
                            .is_some_and(|b| b.is_ascii_whitespace() || b == b'=')
                            && rest.trim_start().starts_with('='))
                        .then(|| (index, format!("{key} = {value}\n")))
                    })
            }
        };
        if let Some((index, text)) = replacement {
            *line = text;
            found[index] = true;
        }
    }
    let mut missing: Vec<String> = replacements
        .iter()
        .zip(found)
        .filter(|(_, seen)| !*seen)
        .map(|((key, value), _)| format!("{key} = {value}\n"))
        .collect();
    if !missing.is_empty() {
        if table_start == lines.len() && lines.last().is_some_and(|line| !line.ends_with('\n')) {
            lines.last_mut().unwrap().push('\n');
        }
        for line in missing.drain(..).rev() {
            lines.insert(table_start, line);
        }
    }
    let composed: String = lines.concat();
    let parsed = Config::parse(&composed).map_err(|_| "composed configuration is invalid")?;
    if parsed.telegram_api_url.as_deref() != Some(profile.telegram_api_url.as_str())
        || parsed.allowed_user_id != profile.allowed_user_id
        || parsed.allowed_chat_id != profile.allowed_chat_id
    {
        return Err("could not compose target backend configuration".into());
    }
    Ok(composed)
}

fn stage_switch_files(
    dir: &Path,
    uid: u32,
    config: &str,
    token: &str,
    name: &str,
) -> Result<PathBuf, String> {
    let meta = fs::symlink_metadata(dir).map_err(|_| "cannot open ~/.arise")?;
    if !private_operator_dir(&meta, uid) {
        return Err("~/.arise must be your own directory with mode 0700".into());
    }
    let suffix: String = OsRng
        .sample_iter(Alphanumeric)
        .take(16)
        .map(char::from)
        .collect();
    let stage = dir.join(format!(".arise-switch.{suffix}"));
    DirBuilder::new()
        .mode(0o700)
        .create(&stage)
        .map_err(|_| "cannot stage local backend update")?;
    let result = (|| -> Result<(), String> {
        write_new(&stage.join(CONFIG_FILE), config)?;
        write_new(&stage.join(TOKEN_FILE), token)?;
        write_new(&stage.join(ACTIVE_FILE), &format!("{name}\n"))?;
        File::open(&stage)
            .and_then(|file| file.sync_all())
            .map_err(|_| "cannot sync staged local backend update".to_owned())
    })();
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&stage);
        return Err(error);
    }
    Ok(stage)
}

fn commit_switch_files(dir: &Path, stage: &Path) -> Result<(), String> {
    let items = [CONFIG_FILE, TOKEN_FILE, ACTIVE_FILE];
    let mut outcomes: Vec<(usize, bool)> = Vec::new();
    for (index, name) in items.iter().enumerate() {
        let destination = dir.join(name);
        let backup = stage.join(format!("previous-{index}"));
        let had_previous = match fs::rename(&destination, &backup) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(_) => {
                restore_switch_files(dir, stage, &outcomes);
                let _ = fs::remove_dir_all(stage);
                return Err("cannot update local backend files".into());
            }
        };
        let staged = stage.join(name);
        if fs::rename(&staged, &destination).is_err() {
            if had_previous {
                let _ = fs::rename(&backup, &destination);
            }
            restore_switch_files(dir, stage, &outcomes);
            let _ = fs::remove_dir_all(stage);
            return Err("cannot update local backend files".into());
        }
        outcomes.push((index, had_previous));
    }
    let _ = fs::remove_dir_all(stage);
    File::open(dir)
        .and_then(|file| file.sync_all())
        .map_err(|_| "cannot sync ~/.arise".into())
}

fn restore_switch_files(dir: &Path, stage: &Path, outcomes: &[(usize, bool)]) {
    let items = [CONFIG_FILE, TOKEN_FILE, ACTIVE_FILE];
    for (index, had_previous) in outcomes.iter().rev() {
        let destination = dir.join(items[*index]);
        let backup = stage.join(format!("previous-{index}"));
        let _ = fs::remove_file(&destination);
        if *had_previous {
            let _ = fs::rename(&backup, &destination);
        }
    }
}

async fn check_token<T: Transport>(transport: &T) -> Result<(), String> {
    let username = tokio::time::timeout(Duration::from_secs(20), transport.get_me())
        .await
        .map_err(|_| "Telegram did not answer the token check")?
        .map_err(pairing::pair_error)?;
    let valid = !username.is_empty()
        && username.len() <= 32
        && username
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_');
    if !valid {
        return Err("Telegram returned an invalid bot username".into());
    }
    Ok(())
}

fn confirm_pairing_change(old: &Config, new: &Profile) -> Result<bool, String> {
    let tty = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(|_| "switching the paired user and chat requires an interactive terminal")?;
    let mut tty_write = &tty;
    writeln!(
        tty_write,
        "This changes the paired user and chat IDs from {}/{} to {}/{}. Type yes to continue:",
        old.allowed_user_id, old.allowed_chat_id, new.allowed_user_id, new.allowed_chat_id
    )
    .map_err(|_| "cannot prompt for confirmation")?;
    let mut answer = String::new();
    BufReader::new(&tty)
        .read_line(&mut answer)
        .map_err(|_| "cannot read confirmation")?;
    Ok(answer.trim() == "yes")
}

/// Orchestrates one switch with injectable transport, confirmation and deployment seams.
#[allow(clippy::too_many_arguments)]
async fn perform_switch<T, F, C, D>(
    dir: &Path,
    uid: u32,
    name: &str,
    make_transport: F,
    mut confirm: C,
    mut deploy: D,
) -> Result<(), String>
where
    T: Transport,
    F: FnOnce(&str, &str) -> Result<T, String>,
    C: FnMut(&Config, &Profile) -> Result<bool, String>,
    D: FnMut(&str, &str) -> Result<(), String>,
{
    check_name(name)?;
    let backends = dir.join(BACKENDS_DIR);
    let (profile, token) = load_profile(&backends, uid, name)?;
    let transport = make_transport(&profile.telegram_api_url, &token)?;
    check_token(&transport).await?;
    let current_text = local_file(&dir.join(CONFIG_FILE), uid, MAX_CONFIG)?;
    let current = Config::parse(&current_text).map_err(|_| "invalid ~/.arise/arise.toml")?;
    let composed = compose_switch_config(&current_text, &profile)?;
    if (current.allowed_user_id, current.allowed_chat_id)
        != (profile.allowed_user_id, profile.allowed_chat_id)
        && !confirm(&current, &profile)?
    {
        return Err("switch cancelled; no changes were made".into());
    }
    let stage = stage_switch_files(dir, uid, &composed, &token, name)?;
    if let Err(error) = deploy(&composed, &token) {
        let _ = fs::remove_dir_all(&stage);
        return Err(error);
    }
    commit_switch_files(dir, &stage)
}

#[cfg(test)]
mod tests;

pub(super) async fn switch(uid: u32, name: &str) -> Result<(), String> {
    check_name(name)?;
    let dir = existing_operator_dir(uid)?
        .ok_or("~/.arise does not exist; run arise setup or create a backend profile first")?;
    ensure_migrated(&dir, uid)?;
    perform_switch(
        &dir,
        uid,
        name,
        |url, token| HttpTransport::new(BotToken::new(token)?, Some(url)).map_err(String::from),
        confirm_pairing_change,
        |config, token| deploy("switch", config, token),
    )
    .await?;
    println!("Switched active backend to `{name}`.");
    Ok(())
}
