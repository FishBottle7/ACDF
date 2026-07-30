use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

#[derive(Debug, Default, Clone)]
pub struct Whitelist {
    names: HashSet<String>,
}

impl Whitelist {
    pub fn load(path: &Path) -> Self {
        let mut wl = Self::default();
        wl.reload(path);
        wl
    }

    pub fn reload(&mut self, path: &Path) {
        self.names.clear();
        if !path.exists() {
            return;
        }
        let Ok(raw) = fs::read_to_string(path) else {
            return;
        };
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            return;
        };
        match v {
            Value::Array(arr) => {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        self.names.insert(Self::normalize(s));
                    }
                }
            }
            Value::String(s) => {
                self.names.insert(Self::normalize(&s));
            }
            _ => {}
        }
    }

    pub fn normalize(name: &str) -> String {
        name.trim()
            .trim_end_matches(".exe")
            .trim_end_matches(".EXE")
            .to_lowercase()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.names.contains(&Self::normalize(name))
    }

    pub fn list(&self) -> Vec<String> {
        let mut v: Vec<_> = self.names.iter().cloned().collect();
        v.sort();
        v
    }

    pub fn add(&mut self, name: &str, path: &Path) -> std::io::Result<()> {
        self.names.insert(Self::normalize(name));
        self.persist(path)
    }

    pub fn remove(&mut self, name: &str, path: &Path) -> std::io::Result<()> {
        self.names.remove(&Self::normalize(name));
        self.persist(path)
    }

    fn persist(&self, path: &Path) -> std::io::Result<()> {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p)?;
        }
        let list = self.list();
        fs::write(
            path,
            serde_json::to_string(&list).unwrap_or_else(|_| "[]".into()),
        )
    }
}
