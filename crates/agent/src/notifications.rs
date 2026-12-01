//! `hypervisor-agent notifications`: the `org.freedesktop.Notifications` server on the user's
//! session bus. Each notification becomes one file in `protocol::NOTIFICATIONS`, which the agent
//! serving the hypervisor collects.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use hypervisor_core::protocol::{NOTIFICATIONS, Notification};
use zbus::zvariant::OwnedValue;

struct Server {
    /// The last notification ID given out.
    last: u32,
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Server {
    #[allow(clippy::too_many_arguments, reason = "the method's D-Bus signature")]
    fn notify(
        &mut self,
        app_name: String,
        replaces_id: u32,
        _app_icon: String,
        summary: String,
        body: String,
        _actions: Vec<String>,
        _hints: HashMap<String, OwnedValue>,
        _expire_timeout: i32,
    ) -> zbus::fdo::Result<u32> {
        let notification = Notification {
            app: app_name,
            summary,
            body,
        };
        post(Path::new(NOTIFICATIONS), &notification)
            .map_err(|error| zbus::fdo::Error::Failed(format!("`{NOTIFICATIONS}`: {error}")))?;
        if replaces_id != 0 {
            return Ok(replaces_id);
        }
        self.last += 1;
        Ok(self.last)
    }

    fn get_capabilities(&self) -> Vec<String> {
        vec!["body".into()]
    }

    fn get_server_information(&self) -> (String, String, String, String) {
        (
            "hypervisor".into(),
            "hypervisor".into(),
            env!("CARGO_PKG_VERSION").into(),
            "1.2".into(),
        )
    }

    fn close_notification(&self, _id: u32) {}
}

/// Owns `org.freedesktop.Notifications` on the session bus and serves it until killed.
pub fn serve() -> zbus::Result<()> {
    let _connection = zbus::blocking::connection::Builder::session()?
        .name("org.freedesktop.Notifications")?
        .serve_at("/org/freedesktop/Notifications", Server { last: 0 })?
        .build()?;
    loop {
        std::thread::park();
    }
}

/// Leaves `notification` in `directory` as `<ns since the epoch>-<pid>.json`, written under a
/// hidden name and renamed.
fn post(directory: &Path, notification: &Notification) -> io::Result<()> {
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let name = format!("{}-{}.json", time.as_nanos(), std::process::id());
    let partial = directory.join(format!(".{name}"));
    fs::write(&partial, serde_json::to_vec(notification)?)?;
    fs::rename(&partial, directory.join(name))
}

/// Takes the notifications left in `directory`, oldest first. A file that is not a notification
/// is removed and skipped.
pub fn collect(directory: &Path) -> io::Result<Vec<Notification>> {
    let mut paths = fs::read_dir(directory)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    paths.retain(|path| {
        path.file_name()
            .is_some_and(|name| !name.as_encoded_bytes().starts_with(b"."))
    });
    paths.sort();
    let mut notifications = Vec::new();
    for path in paths {
        let bytes = fs::read(&path)?;
        fs::remove_file(&path)?;
        match serde_json::from_slice(&bytes) {
            Ok(notification) => notifications.push(notification),
            Err(error) => eprintln!("`{}`: {error}", path.display()),
        }
    }
    Ok(notifications)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posted_notifications_are_collected_once_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let notification = |summary: &str| Notification {
            app: "check".into(),
            summary: summary.into(),
            body: "body".into(),
        };
        post(dir.path(), &notification("first")).unwrap();
        post(dir.path(), &notification("second")).unwrap();
        fs::write(dir.path().join(".partial"), b"{").unwrap();
        fs::write(dir.path().join("1-1.json"), b"not json").unwrap();
        assert_eq!(
            collect(dir.path()).unwrap(),
            [notification("first"), notification("second")]
        );
        assert_eq!(collect(dir.path()).unwrap(), []);
        assert!(dir.path().join(".partial").exists());
    }
}
