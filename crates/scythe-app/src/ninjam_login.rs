//! The last NINJAM login, kept in Scythe's config folder (`ninjam.json`) as ReaNINJAM keeps
//! its own in `reaninjam.ini` beside REAPER's settings: never in the project. The server, user
//! name and anonymous switch are always kept; the password only when the user chose to remember
//! it (ReaNINJAM's "Remember password", which writes an empty password otherwise).

use std::io::Write as _;
use std::path::{Path, PathBuf};

use scythe_engine::stock::ninjam::Login;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub anonymous: bool,
    #[serde(default)]
    pub remember_password: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

impl Saved {
    pub fn new(login: &Login, remember_password: bool) -> Self {
        Self {
            host: login.host.clone(),
            user: login.user.clone(),
            anonymous: login.anonymous,
            remember_password,
            password: remember_password.then(|| login.password.clone()),
        }
    }

    /// The login to start from; the server's license is agreed to anew each time.
    pub fn login(&self) -> Login {
        Login {
            host: self.host.clone(),
            user: self.user.clone(),
            password: if self.remember_password { self.password.clone().unwrap_or_default() } else { String::new() },
            anonymous: self.anonymous,
            agree: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LoginStore {
    path: PathBuf,
}

impl LoginStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn default_location() -> Self {
        Self::new(crate::nam::tone3000::config_dir().join("ninjam.json"))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Option<Saved> {
        serde_json::from_slice(&std::fs::read(&self.path).ok()?).ok()
    }

    /// Writes a fresh file created with mode 0600 and moves it into place, so a remembered
    /// password is never readable by others.
    pub fn save(&self, saved: &Saved) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("tmp");
        let _ = std::fs::remove_file(&tmp);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&tmp)?;
        file.write_all(&serde_json::to_vec_pretty(saved).map_err(std::io::Error::other)?)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, &self.path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(name: &str) -> LoginStore {
        let dir = std::env::temp_dir().join(format!("scythe-ninjam-login-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        LoginStore::new(dir.join("scythe").join("ninjam.json"))
    }

    fn login() -> Login {
        Login { host: "jam.example:2050".into(), user: "me".into(), password: "secret".into(), ..Default::default() }
    }

    #[test]
    fn the_password_is_kept_only_when_remembered() {
        let s = store("forget");
        assert_eq!(s.load(), None);
        s.save(&Saved::new(&login(), false)).unwrap();
        let text = std::fs::read_to_string(s.path()).unwrap();
        assert!(!text.contains("secret"), "{text}");
        let back = s.load().unwrap().login();
        assert_eq!(back, Login { password: String::new(), ..login() });

        s.save(&Saved::new(&Login { agree: true, anonymous: true, ..login() }, true)).unwrap();
        let back = s.load().unwrap();
        assert!(back.remember_password);
        assert_eq!(back.login(), Login { anonymous: true, ..login() }, "the license is agreed to anew");
        let _ = std::fs::remove_dir_all(s.path().parent().unwrap().parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_read_it() {
        use std::os::unix::fs::PermissionsExt;
        let s = store("mode");
        s.save(&Saved::new(&login(), true)).unwrap();
        std::fs::set_permissions(s.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
        s.save(&Saved::new(&login(), true)).unwrap();
        assert_eq!(std::fs::metadata(s.path()).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(s.path().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn a_damaged_file_is_no_login() {
        let s = store("damaged");
        std::fs::create_dir_all(s.path().parent().unwrap()).unwrap();
        std::fs::write(s.path(), b"{not json").unwrap();
        assert_eq!(s.load(), None);
        let _ = std::fs::remove_dir_all(s.path().parent().unwrap().parent().unwrap());
    }
}
