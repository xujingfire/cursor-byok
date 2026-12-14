//! Integrates local application settings.
mod desktop;

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use serde_json::Value;

use self::desktop::Desktop;
use crate::{Error, Result};

const NO_PROXY_KEY: &str = "http.noProxy";
const PROXY_KEY: &str = "http.proxy";
const PRINCIPAL: &str = "http.proxyKerberosServicePrincipal";
const SUPPORT: &str = "http.proxySupport";
const DISABLE_HTTP2: &str = "cursor.general.disableHttp2";
const DISABLE_SSE: &str = "cursor.general.disableHttp1SSE";
const SYSTEM_CERTIFICATES: &str = "http.experimental.systemCertificatesV2";

const MACHINE_USE_LOCAL_PROXY_KEY: &str = "http.useLocalProxyConfiguration";
const MACHINE_MANAGED_KEYS: [&str; 3] = [MACHINE_USE_LOCAL_PROXY_KEY, PROXY_KEY, SUPPORT];

pub(super) fn resolve_home() -> Result<PathBuf> {
    dirs::home_dir().ok_or_else(|| Error::Config("cannot resolve user home directory".into()))
}

fn uses_real_home(home: &Path) -> bool {
    dirs::home_dir().as_deref() == Some(home)
}

fn desktop_settings_path(home: &Path) -> Result<PathBuf> {
    match std::env::consts::OS {
        "macos" => Ok(home.join("Library/Application Support/Cursor/User/settings.json")),
        "windows" => {
            let root = if uses_real_home(home) {
                std::env::var_os("APPDATA")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join("AppData/Roaming"))
            } else {
                home.join("AppData/Roaming")
            };
            Ok(root.join("Cursor/User/settings.json"))
        }
        "linux" => {
            let root = if uses_real_home(home) {
                std::env::var_os("XDG_CONFIG_HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".config"))
            } else {
                home.join(".config")
            };
            Ok(root.join("Cursor/User/settings.json"))
        }
        platform => Err(Error::Config(format!(
            "Cursor settings are unsupported on {platform}"
        ))),
    }
}

fn cursor_server_present(home: &Path) -> bool {
    home.join(".cursor-server").is_dir()
}

fn machine_settings_path(home: &Path) -> PathBuf {
    home.join(".cursor-server/data/Machine/settings.json")
}

fn read_at(path: &Path) -> Result<BTreeMap<String, Value>> {
    let data = match fs::read_to_string(path) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error.into()),
    };
    if data.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    json5::from_str(&data)
        .map_err(|error| Error::Config(format!("parse Cursor settings JSONC: {error}")))
}

fn write_machine_at(path: &Path, settings: &BTreeMap<String, Value>) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let payload = [serde_json::to_vec_pretty(settings)?.as_slice(), b"\n"].concat();
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, &payload)?;
    match fs::rename(&temp, path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {
            fs::write(path, &payload)?;
            let _ = fs::remove_file(&temp);
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

fn owns_desktop_proxy(settings: &Desktop<'_>, proxy_url: &str) -> bool {
    settings.get(PROXY_KEY).as_ref().and_then(Value::as_str) == Some(proxy_url)
        && settings.get(PRINCIPAL).as_ref().and_then(Value::as_str) == Some(proxy_url)
        && settings.get(SUPPORT).as_ref().and_then(Value::as_str) == Some("on")
}

fn uses_sse(settings: &Desktop<'_>) -> bool {
    settings.get(DISABLE_HTTP2) == Some(Value::Bool(true))
        && settings.get(DISABLE_SSE) != Some(Value::Bool(true))
}

fn apply_transport(settings: &Desktop<'_>) {
    settings.set(DISABLE_HTTP2, true);
    if settings.get(DISABLE_SSE) == Some(Value::Bool(true)) {
        settings.set(DISABLE_SSE, false);
    }
}

/// Only check the running Agent Host once the IDE has had a cycle to reload settings.
pub(super) fn ensure_transport(home: &Path, proxy_url: &str) -> Result<bool> {
    let path = desktop_settings_path(home)?;
    let desktop = Desktop::read(&path)?;
    if !owns_desktop_proxy(&desktop, proxy_url)
        || [DISABLE_HTTP2, DISABLE_SSE]
            .iter()
            .any(|key| !matches!(desktop.get(key), None | Some(Value::Bool(_))))
    {
        return Ok(false);
    }
    if uses_sse(&desktop) {
        return Ok(true);
    }
    apply_transport(&desktop);
    desktop.save()?;
    tracing::info!("restored Grok Build HTTP/1.1 SSE settings");
    Ok(false)
}

fn apply_machine_proxy(settings: &mut BTreeMap<String, Value>, proxy_url: &str) {
    settings.remove(NO_PROXY_KEY);
    settings.insert(MACHINE_USE_LOCAL_PROXY_KEY.into(), Value::Bool(false));
    settings.insert(PROXY_KEY.into(), Value::String(proxy_url.into()));
    settings.insert(SUPPORT.into(), Value::String("override".into()));
}

fn machine_settings_match(settings: &BTreeMap<String, Value>, proxy_url: &str) -> bool {
    settings.get(MACHINE_USE_LOCAL_PROXY_KEY) == Some(&Value::Bool(false))
        && settings.get(PROXY_KEY).and_then(Value::as_str) == Some(proxy_url)
        && settings.get(SUPPORT).and_then(Value::as_str) == Some("override")
}

#[derive(Clone, Copy, Default)]
pub(super) struct TransportPreferences {
    disable_http2: Option<bool>,
    disable_sse: Option<bool>,
}

fn write_proxy_settings_at(home: &Path, proxy_url: &str) -> Result<TransportPreferences> {
    let desktop_path = desktop_settings_path(home)?;
    let desktop = Desktop::read(&desktop_path)?;
    let original = TransportPreferences {
        disable_http2: desktop.get(DISABLE_HTTP2).and_then(|v| v.as_bool()),
        disable_sse: desktop.get(DISABLE_SSE).and_then(|v| v.as_bool()),
    };
    if !owns_desktop_proxy(&desktop, proxy_url) {
        desktop.remove(NO_PROXY_KEY);
    }
    desktop.set(PROXY_KEY, proxy_url);
    desktop.set(PRINCIPAL, proxy_url);
    desktop.set(SUPPORT, "on");
    desktop.set(SYSTEM_CERTIFICATES, true);
    apply_transport(&desktop);
    desktop.save()?;

    // A partially edited Remote SSH file must never strand the local IDE on a dead proxy.
    if let Err(error) = sync_machine_proxy(home, proxy_url) {
        tracing::warn!(%error, "could not sync Cursor Remote SSH proxy settings");
    }
    Ok(original)
}

fn sync_machine_proxy(home: &Path, proxy_url: &str) -> Result<()> {
    if cursor_server_present(home) {
        let machine_path = machine_settings_path(home);
        let mut machine = read_at(&machine_path)?;
        if !machine_settings_match(&machine, proxy_url) || machine.contains_key(NO_PROXY_KEY) {
            apply_machine_proxy(&mut machine, proxy_url);
            write_machine_at(&machine_path, &machine)?;
        }
    }
    Ok(())
}

fn clear_proxy_settings_at(
    home: &Path,
    proxy_url: &str,
    original: TransportPreferences,
) -> Result<()> {
    let desktop_path = desktop_settings_path(home)?;
    let desktop = Desktop::read(&desktop_path)?;
    if owns_desktop_proxy(&desktop, proxy_url) {
        for key in [PROXY_KEY, PRINCIPAL, SUPPORT] {
            desktop.remove(key);
        }
        if desktop.get(SYSTEM_CERTIFICATES) == Some(Value::Bool(true)) {
            desktop.remove(SYSTEM_CERTIFICATES);
        }
        for (key, managed, previous) in [
            (DISABLE_HTTP2, true, original.disable_http2),
            (DISABLE_SSE, false, original.disable_sse),
        ] {
            if desktop.get(key) == Some(Value::Bool(managed)) {
                match previous {
                    Some(value) => desktop.set(key, value),
                    None => desktop.remove(key),
                }
            }
        }
        desktop.save()?;
    }

    let machine_path = machine_settings_path(home);
    if machine_path.is_file() {
        let mut machine = read_at(&machine_path)?;
        if machine_settings_match(&machine, proxy_url) {
            for key in MACHINE_MANAGED_KEYS {
                machine.remove(key);
            }
            write_machine_at(&machine_path, &machine)?;
        }
    }
    Ok(())
}

fn settings_match_at(home: &Path, proxy_url: &str) -> Result<bool> {
    let desktop_path = desktop_settings_path(home)?;
    let desktop = Desktop::read(&desktop_path)?;
    if !owns_desktop_proxy(&desktop, proxy_url)
        || !uses_sse(&desktop)
        || desktop.get(SYSTEM_CERTIFICATES) != Some(Value::Bool(true))
    {
        return Ok(false);
    }
    if cursor_server_present(home) {
        let machine_path = machine_settings_path(home);
        return Ok(
            read_at(&machine_path).is_ok_and(|machine| machine_settings_match(&machine, proxy_url))
        );
    }
    Ok(true)
}

pub(super) fn write_proxy_settings(proxy_url: &str) -> Result<TransportPreferences> {
    write_proxy_settings_at(&resolve_home()?, proxy_url)
}

pub(super) fn clear_proxy_settings(proxy_url: &str, original: TransportPreferences) -> Result<()> {
    clear_proxy_settings_at(&resolve_home()?, proxy_url, original)
}

pub fn refresh_settings(proxy_url: &str) -> Result<bool> {
    let home = resolve_home()?;
    if settings_match_at(&home, proxy_url)? {
        return Ok(true);
    }
    // Remote SSH may have been installed since startup. Only resync on a
    // status refresh and while the desktop still uses our proxy.
    if !owns_desktop_proxy(&Desktop::read(&desktop_settings_path(&home)?)?, proxy_url) {
        return Ok(false);
    }
    write_proxy_settings_at(&home, proxy_url)?;
    settings_match_at(&home, proxy_url)
}

pub fn clear_stale_managed_settings() -> Result<()> {
    let home = resolve_home()?;
    let path = desktop_settings_path(&home)?;
    let settings = Desktop::read(&path)?;
    let Some(Value::String(proxy_url)) = settings.get(PROXY_KEY) else {
        return Ok(());
    };
    let loopback = proxy_url
        .parse::<reqwest::Url>()
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .is_some_and(|host| matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]"));
    if loopback
        && owns_desktop_proxy(&settings, &proxy_url)
        && settings.get(SYSTEM_CERTIFICATES) == Some(Value::Bool(true))
    {
        clear_proxy_settings_at(&home, &proxy_url, TransportPreferences::default())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    const PROXY: &str = "http://127.0.0.1:18789";

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    use std::sync::Mutex;

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    const OWNED: &str = r#"{
  // Keep my editor settings and comments.
  "editor.fontSize": 17,
  "http.proxy": "http://127.0.0.1:18789",
  "http.proxyKerberosServicePrincipal": "http://127.0.0.1:18789",
  "http.proxySupport": "on",
  "http.noProxy": ["example.org"], // keep this too
}"#;

    fn write_desktop(home: &Path, data: &str) -> PathBuf {
        let path = desktop_settings_path(home).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, data).unwrap();
        path
    }

    #[test]
    fn missing_http2_flag_repairs_only_desktop_transport_then_waits_one_cycle() {
        let home = tempfile::tempdir().unwrap();
        let path = write_desktop(home.path(), OWNED);
        let machine = machine_settings_path(home.path());
        fs::create_dir_all(machine.parent().unwrap()).unwrap();
        fs::write(&machine, "// currently being edited\n{").unwrap();

        assert!(!ensure_transport(home.path(), PROXY).unwrap());
        let repaired = fs::read_to_string(&path).unwrap();
        assert!(repaired.contains("// Keep my editor settings and comments."));
        assert!(repaired.contains(r#""http.noProxy": ["example.org"], // keep this too"#));
        let mut expected: BTreeMap<String, Value> = json5::from_str(OWNED).unwrap();
        expected.insert(DISABLE_HTTP2.into(), json!(true));
        assert_eq!(read_at(&path).unwrap(), expected);
        assert!(ensure_transport(home.path(), PROXY).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), repaired);
        assert_eq!(
            fs::read_to_string(&machine).unwrap(),
            "// currently being edited\n{"
        );
    }

    #[test]
    fn explicit_takeover_and_repair_select_http11_sse_and_keep_unrelated_jsonc() {
        let home = tempfile::tempdir().unwrap();
        let path = write_desktop(
            home.path(),
            r#"{
  // user preference
  "editor.fontSize": 17,
  "cursor.general.disableHttp1SSE": true,
}"#,
        );
        let original = write_proxy_settings_at(home.path(), PROXY).unwrap();
        assert!(settings_match_at(home.path(), PROXY).unwrap());
        assert_eq!(
            read_at(&path).unwrap().get(DISABLE_SSE),
            Some(&json!(false))
        );
        let current = fs::read_to_string(&path).unwrap();
        let changed = current
            .replace(
                r#""cursor.general.disableHttp2": true"#,
                r#""cursor.general.disableHttp2": false"#,
            )
            .replace(
                r#""cursor.general.disableHttp1SSE": false"#,
                r#""cursor.general.disableHttp1SSE": true"#,
            );
        fs::write(&path, &changed).unwrap();
        assert!(!settings_match_at(home.path(), PROXY).unwrap());
        assert!(!ensure_transport(home.path(), PROXY).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), current);
        clear_proxy_settings_at(home.path(), PROXY, original).unwrap();
        assert_eq!(read_at(&path).unwrap().get(DISABLE_SSE), Some(&json!(true)));
        assert!(fs::read_to_string(&path)
            .unwrap()
            .contains("// user preference"));
        assert!(!read_at(&path).unwrap().contains_key(PROXY_KEY));
        assert!(!ensure_transport(home.path(), PROXY).unwrap());
    }

    #[test]
    fn repair_and_cleanup_skip_missing_or_unowned_settings() {
        let home = tempfile::tempdir().unwrap();
        assert!(!ensure_transport(home.path(), PROXY).unwrap());
        assert!(!desktop_settings_path(home.path()).unwrap().exists());
        for changed in [
            OWNED.replacen(PROXY, "http://127.0.0.1:1", 1),
            OWNED.replace(PRINCIPAL, "anotherSetting"),
            OWNED.replace("\"on\"", "\"override\""),
        ] {
            let path = write_desktop(home.path(), &changed);
            assert!(!ensure_transport(home.path(), PROXY).unwrap());
            clear_proxy_settings_at(home.path(), PROXY, TransportPreferences::default()).unwrap();
            assert_eq!(fs::read_to_string(path).unwrap(), changed);
        }
    }

    #[test]
    fn repair_does_not_overwrite_invalid_or_concurrently_changed_settings() {
        let home = tempfile::tempdir().unwrap();
        let path = write_desktop(home.path(), OWNED);
        let desktop = Desktop::read(&path).unwrap();
        apply_transport(&desktop);
        fs::write(&path, "{").unwrap();
        assert!(desktop.save().is_err());
        assert!(ensure_transport(home.path(), PROXY).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "{");
        let ambiguous = OWNED.replace('}', r#""http.proxy": "http://localhost:8000"}"#);
        let path = write_desktop(home.path(), &ambiguous);
        assert!(ensure_transport(home.path(), PROXY).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), ambiguous);
    }

    #[test]
    fn invalid_machine_file_does_not_disable_the_desktop_proxy() {
        let home = tempfile::tempdir().unwrap();
        let machine = machine_settings_path(home.path());
        fs::create_dir_all(machine.parent().unwrap()).unwrap();
        fs::write(&machine, "{").unwrap();
        write_proxy_settings_at(home.path(), PROXY).unwrap();
        assert!(ensure_transport(home.path(), PROXY).unwrap());
        assert!(!settings_match_at(home.path(), PROXY).unwrap());
        assert_eq!(fs::read_to_string(machine).unwrap(), "{");
    }

    #[cfg(unix)]
    #[test]
    fn desktop_repairs_preserve_file_permissions_and_matching_settings_are_not_rewritten() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let home = tempfile::tempdir().unwrap();
        let path = write_desktop(home.path(), OWNED);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        write_proxy_settings_at(home.path(), PROXY).unwrap();
        let metadata = fs::metadata(&path).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o640);
        write_proxy_settings_at(home.path(), PROXY).unwrap();
        assert!(ensure_transport(home.path(), PROXY).unwrap());
        assert_eq!(fs::metadata(path).unwrap().ino(), metadata.ino());
    }

    #[test]
    fn without_cursor_server_does_not_create_it() {
        let home = tempfile::tempdir().unwrap();
        write_proxy_settings_at(home.path(), PROXY).unwrap();
        assert!(!home.path().join(".cursor-server").exists());
        assert!(desktop_settings_path(home.path()).unwrap().is_file());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn custom_home_stays_under_home_when_xdg_config_home_set() {
        let _guard = ENV_LOCK.lock().unwrap();
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("XDG_CONFIG_HOME");
        // SAFETY: ENV_LOCK serializes mutation of process environment variables.
        unsafe { std::env::set_var("XDG_CONFIG_HOME", outside.path()) };

        write_proxy_settings_at(home.path(), PROXY).unwrap();

        let desktop = desktop_settings_path(home.path()).unwrap();
        assert!(desktop.starts_with(home.path()));
        assert!(desktop.is_file());
        assert!(!outside.path().join("Cursor").exists());

        match previous {
            Some(value) => unsafe { std::env::set_var("XDG_CONFIG_HOME", value) },
            None => unsafe { std::env::remove_var("XDG_CONFIG_HOME") },
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn custom_home_stays_under_home_when_appdata_set() {
        let _guard = ENV_LOCK.lock().unwrap();
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("APPDATA");
        // SAFETY: ENV_LOCK serializes mutation of process environment variables.
        unsafe { std::env::set_var("APPDATA", outside.path()) };

        write_proxy_settings_at(home.path(), PROXY).unwrap();

        let desktop = desktop_settings_path(home.path()).unwrap();
        assert!(desktop.starts_with(home.path()));
        assert!(desktop.is_file());
        assert!(!outside.path().join("Cursor").exists());

        match previous {
            Some(value) => unsafe { std::env::set_var("APPDATA", value) },
            None => unsafe { std::env::remove_var("APPDATA") },
        }
    }

    #[test]
    fn with_cursor_server_writes_machine_settings() {
        let home = tempfile::tempdir().unwrap();
        let machine_dir = home.path().join(".cursor-server/data/Machine");
        fs::create_dir_all(&machine_dir).unwrap();
        let machine_path = machine_dir.join("settings.json");
        fs::write(
            &machine_path,
            r#"{
  // keep me
  "editor.fontSize": 14,
  "http.noProxy": ["localhost"]
}"#,
        )
        .unwrap();

        write_proxy_settings_at(home.path(), PROXY).unwrap();

        let machine: BTreeMap<String, Value> =
            json5::from_str(&fs::read_to_string(&machine_path).unwrap()).unwrap();
        assert_eq!(machine.get("editor.fontSize"), Some(&json!(14)));
        assert!(!machine.contains_key(NO_PROXY_KEY));
        assert_eq!(
            machine.get(MACHINE_USE_LOCAL_PROXY_KEY),
            Some(&Value::Bool(false))
        );
        assert_eq!(machine.get(PROXY_KEY), Some(&Value::String(PROXY.into())));
        assert_eq!(
            machine.get(SUPPORT),
            Some(&Value::String("override".into()))
        );
    }

    #[test]
    fn settings_match_requires_machine_settings_when_cursor_server_exists() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join(".cursor-server")).unwrap();
        write_proxy_settings_at(home.path(), PROXY).unwrap();
        assert!(settings_match_at(home.path(), PROXY).unwrap());

        let machine_path = machine_settings_path(home.path());
        fs::remove_file(machine_path).unwrap();
        assert!(!settings_match_at(home.path(), PROXY).unwrap());

        write_proxy_settings_at(home.path(), PROXY).unwrap();
        assert!(settings_match_at(home.path(), PROXY).unwrap());

        let mut machine = read_at(&machine_settings_path(home.path())).unwrap();
        machine.insert(PROXY_KEY.into(), Value::String("http://127.0.0.1:1".into()));
        write_machine_at(&machine_settings_path(home.path()), &machine).unwrap();
        assert!(!settings_match_at(home.path(), PROXY).unwrap());
    }

    #[test]
    fn clear_proxy_settings_keeps_unrelated_machine_keys() {
        let home = tempfile::tempdir().unwrap();
        let machine_dir = home.path().join(".cursor-server/data/Machine");
        fs::create_dir_all(&machine_dir).unwrap();
        let machine_path = machine_dir.join("settings.json");
        fs::write(
            &machine_path,
            r#"{"editor.fontSize": 16, "http.proxy": "http://127.0.0.1:18789"}"#,
        )
        .unwrap();
        write_proxy_settings_at(home.path(), PROXY).unwrap();

        clear_proxy_settings_at(home.path(), PROXY, TransportPreferences::default()).unwrap();

        let machine: BTreeMap<String, Value> =
            json5::from_str(&fs::read_to_string(&machine_path).unwrap()).unwrap();
        assert_eq!(machine.get("editor.fontSize"), Some(&json!(16)));
        for key in MACHINE_MANAGED_KEYS {
            assert!(!machine.contains_key(key));
        }
    }
}
