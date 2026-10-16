//! A service's environment file (`.env.lite`), made from its template (`.env.lite.example`) when
//! it is missing: WeKnora will not start without one, and an installer cannot make secrets.
//!
//! Values already there are never changed — `SYSTEM_AES_KEY` encrypts fields in WeKnora's
//! database, so a new key would make them unreadable. Keys a newer template brings are appended.

use std::path::Path;

/// Secrets made fresh for a new file: (key, bytes of randomness, as hex).
const SECRETS: &[(&str, usize)] = &[("SYSTEM_AES_KEY", 16), ("JWT_SECRET", 32)];
/// Values set in a new file whatever the template says.
const SET: &[(&str, &str)] = &[
    ("GIN_MODE", "release"),
    ("LOG_LEVEL", "info"),
    ("OLLAMA_BASE_URL", "http://127.0.0.1:11434"),
];

/// What [`ensure`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The file was made from the template.
    Created,
    /// It was there and complete.
    Kept,
    /// Keys of a newer template were appended.
    Merged(Vec<String>),
    /// No template to make one from: nothing to do.
    NoTemplate,
}

fn key_of(line: &str) -> Option<&str> {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') {
        return None;
    }
    t.split_once('=').map(|(k, _)| k.trim()).filter(|k| !k.is_empty())
}

/// Make sure `dir\<env_file>` exists, from `dir\<env_file>.example` when it does not.
pub fn ensure(dir: &Path, env_file: &str) -> Result<Outcome, String> {
    let target = dir.join(env_file);
    let template_path = dir.join(format!("{env_file}.example"));
    let template = std::fs::read_to_string(&template_path).ok();
    if let Ok(existing) = std::fs::read_to_string(&target) {
        let Some(template) = template else {
            return Ok(Outcome::Kept);
        };
        let have: std::collections::HashSet<&str> = existing.lines().filter_map(key_of).collect();
        let missing: Vec<&str> = template
            .lines()
            .filter(|l| key_of(l).is_some_and(|k| !have.contains(k)))
            .collect();
        if missing.is_empty() {
            return Ok(Outcome::Kept);
        }
        let mut text = existing.trim_end().to_owned();
        text.push('\n');
        let mut added = Vec::new();
        for line in missing {
            let key = key_of(line).unwrap_or_default();
            let value = fresh_value(key).unwrap_or_else(|| line.trim().to_owned());
            text.push_str(&value);
            text.push('\n');
            added.push(key.to_owned());
        }
        write_atomic(&target, &text)?;
        return Ok(Outcome::Merged(added));
    }
    let Some(template) = template else {
        return Ok(Outcome::NoTemplate);
    };
    let mut out = String::new();
    for line in template.lines() {
        let Some(key) = key_of(line) else { continue };
        out.push_str(&fresh_value(key).unwrap_or_else(|| line.trim().to_owned()));
        out.push('\n');
    }
    write_atomic(&target, &out)?;
    // WeKnora keeps uploaded files here and does not make the folder itself.
    let _ = std::fs::create_dir_all(dir.join("data").join("files"));
    Ok(Outcome::Created)
}

/// `KEY=value` for a key this module decides (a secret or a fixed value).
fn fresh_value(key: &str) -> Option<String> {
    if let Some((_, n)) = SECRETS.iter().find(|(k, _)| *k == key) {
        return Some(format!("{key}={}", crate::random_hex(*n)));
    }
    SET.iter()
        .find(|(k, _)| *k == key)
        .map(|(k, v)| format!("{k}={v}"))
}

pub(crate) fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension("oa-tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEMPLATE: &str =
        "# WeKnora\nGIN_MODE=debug\nSYSTEM_AES_KEY=change-me\nJWT_SECRET=\nDB_DRIVER=sqlite\n";

    #[test]
    fn a_missing_file_is_made_with_fresh_secrets_and_existing_secrets_are_never_changed() {
        let tmp = tempfile::tempdir().expect("tmp");
        std::fs::write(tmp.path().join(".env.lite.example"), TEMPLATE).expect("template");
        assert_eq!(ensure(tmp.path(), ".env.lite"), Ok(Outcome::Created));
        let text = std::fs::read_to_string(tmp.path().join(".env.lite")).expect("env");
        assert!(
            text.contains("GIN_MODE=release") && text.contains("DB_DRIVER=sqlite"),
            "{text}"
        );
        let key = text
            .lines()
            .find(|l| l.starts_with("SYSTEM_AES_KEY="))
            .expect("key")
            .to_owned();
        assert_eq!(key.len(), "SYSTEM_AES_KEY=".len() + 32);
        assert!(!text.contains("change-me"));
        assert!(tmp.path().join("data").join("files").is_dir());
        assert_eq!(ensure(tmp.path(), ".env.lite"), Ok(Outcome::Kept));
        std::fs::write(
            tmp.path().join(".env.lite.example"),
            format!("{TEMPLATE}NEW_KEY=1\n"),
        )
        .expect("t2");
        assert_eq!(
            ensure(tmp.path(), ".env.lite"),
            Ok(Outcome::Merged(vec!["NEW_KEY".into()]))
        );
        let again = std::fs::read_to_string(tmp.path().join(".env.lite")).expect("env");
        assert!(again.contains(&key), "the AES key stays");
        assert!(again.contains("NEW_KEY=1"));
    }

    #[test]
    fn without_a_template_nothing_happens() {
        let tmp = tempfile::tempdir().expect("tmp");
        assert_eq!(ensure(tmp.path(), ".env.lite"), Ok(Outcome::NoTemplate));
        assert!(!tmp.path().join(".env.lite").exists());
    }
}
