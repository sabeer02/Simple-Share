use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedLocation {
    pub id: String,
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AppConfig {
    pub locations: Vec<SavedLocation>,
}

pub fn default_config_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("simple-share").join("locations.json");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home)
        .join(".config")
        .join("simple-share")
        .join("locations.json")
}

pub fn expand_tilde(input: &str) -> PathBuf {
    let trimmed = input.trim();
    if trimmed == "~" {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home);
        }
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(trimmed)
}

pub fn load_or_init_config(config_path: &Path) -> AppConfig {
    if let Ok(data) = fs::read_to_string(config_path) {
        if let Ok(cfg) = serde_json::from_str::<AppConfig>(&data) {
            return cfg;
        }
    }

    // First-run defaults: pick existing common Ubuntu folders or create ~/SimpleShare
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    let home_path = PathBuf::from(&home);
    let mut locations = Vec::new();

    let candidates = [
        ("downloads", "Downloads", home_path.join("Downloads")),
        ("pictures", "Pictures", home_path.join("Pictures")),
        ("videos", "Videos", home_path.join("Videos")),
    ];

    for (id, name, dir) in candidates {
        if dir.is_dir() {
            locations.push(SavedLocation {
                id: id.to_string(),
                name: name.to_string(),
                path: dir.to_string_lossy().to_string(),
            });
        }
    }

    if locations.is_empty() {
        let fallback = home_path.join("SimpleShare");
        let _ = fs::create_dir_all(&fallback);
        locations.push(SavedLocation {
            id: "simple-share".to_string(),
            name: "Simple Share".to_string(),
            path: fallback.to_string_lossy().to_string(),
        });
    }

    let cfg = AppConfig { locations };
    let _ = save_config(config_path, &cfg);
    cfg
}

pub fn save_config(config_path: &Path, cfg: &AppConfig) -> std::io::Result<()> {
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(cfg)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    fs::write(config_path, json)
}

/// Ensures a filename is a single safe path segment with no traversal or path separators.
pub fn sanitize_filename(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return None;
    }
    let path = Path::new(trimmed);
    let mut comps = path.components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(name)), None) => {
            let s = name.to_string_lossy().to_string();
            if s.contains('/') || s.contains('\\') || s.contains('\0') {
                None
            } else {
                Some(s)
            }
        }
        _ => None,
    }
}

/// Picks a non-colliding filename inside `dir` (e.g. `photo (1).jpg`) so uploads never overwrite existing files.
pub fn unique_dest_path(dir: &Path, filename: &str) -> (PathBuf, String) {
    let candidate = dir.join(filename);
    if !candidate.exists() {
        return (candidate, filename.to_string());
    }

    let path = Path::new(filename);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(filename);
    let ext = path.extension().and_then(|e| e.to_str());

    for n in 1..10_000 {
        let next_name = match ext {
            Some(e) => format!("{stem} ({n}).{e}"),
            None => format!("{stem} ({n})"),
        };
        let next_path = dir.join(&next_name);
        if !next_path.exists() {
            return (next_path, next_name);
        }
    }

    let fallback_name = format!(
        "{stem}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    );
    (dir.join(&fallback_name), fallback_name)
}
