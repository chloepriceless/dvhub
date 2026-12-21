//! Pfade des Prozesses (Node: `CONFIG_PATH`, `dataDir` neben der Config, `public/` im App-Ordner).

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// `config.json` (Node `DV_APP_CONFIG` oder `<app>/config.json`).
    pub config: PathBuf,
    /// Ordner für Zustandsdateien (`control_state.json`, `battery_grid_share.json`, `license_state.json` …);
    /// Node: `DV_DATA_DIR || __dirname`.
    pub data_dir: PathBuf,
    /// Statische Oberfläche (`dvhub/public` aus Node @84694cce, A7).
    pub public_dir: PathBuf,
    /// Herstellerprofile (`hersteller/*.json`).
    pub profiles_dir: PathBuf,
}

impl Paths {
    /// Datenordner wie Node (`server.js:304,1321`, `path.join(DATA_DIR || __dirname, …)`): `DV_DATA_DIR`, sonst der
    /// Programmordner, also der Ordner über `public/` – nie der Ordner der Config, sonst sähe 1.1 einen von 1.0.x
    /// gespeicherten Not-Halt nicht (und umgekehrt). Heißt der Oberflächen-Ordner anders (Prüfstand), gibt es keinen
    /// Programmordner; dann der Ordner der Config.
    pub fn from_config(config: &Path, public_dir: PathBuf, profiles_dir: PathBuf) -> Self {
        let env = std::env::var_os("DV_DATA_DIR").filter(|v| !v.is_empty()).map(PathBuf::from);
        Self::from_config_with_data_dir(config, public_dir, profiles_dir, env)
    }

    /// Wie [`Self::from_config`] mit ausdrücklichem `DV_DATA_DIR` (`None` = Programmordner).
    pub fn from_config_with_data_dir(config: &Path, public_dir: PathBuf, profiles_dir: PathBuf, data_dir: Option<PathBuf>) -> Self {
        let app_dir = || public_dir.parent().filter(|_| public_dir.file_name().is_some_and(|n| n == "public"));
        let data_dir = data_dir.or_else(|| app_dir().map(Path::to_path_buf)).or_else(|| config.parent().map(Path::to_path_buf));
        let data_dir = data_dir.unwrap_or_else(|| PathBuf::from("."));
        Self { config: config.to_path_buf(), data_dir, public_dir, profiles_dir }
    }

    /// Alles unter einem Ordner (Tests).
    pub fn for_tests(root: impl Into<PathBuf>) -> Self {
        let r = root.into();
        Self { config: r.join("config.json"), data_dir: r.clone(), public_dir: r.join("public"), profiles_dir: r.join("hersteller") }
    }

    /// Zustandsdatei im Datenordner.
    pub fn state_file(&self, name: &str) -> PathBuf {
        self.data_dir.join(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Config woanders, kein `DV_DATA_DIR` → wie Node `__dirname`, nicht neben der Config.
    #[test]
    fn datenordner_wie_node() {
        let p = |public: &str, env: Option<&str>| {
            let cfg = Path::new("/etc/dvhub/config.json");
            Paths::from_config_with_data_dir(cfg, public.into(), "/app/hersteller".into(), env.map(PathBuf::from))
        };
        assert_eq!(p("/app/public", None).state_file("control_state.json"), PathBuf::from("/app/control_state.json"));
        assert_eq!(p("/app/public", Some("/var/lib/dvhub")).data_dir, PathBuf::from("/var/lib/dvhub"));
        assert_eq!(p("/pruefstand/ui", None).data_dir, PathBuf::from("/etc/dvhub"), "kein Programmordner erkennbar");
    }
}
