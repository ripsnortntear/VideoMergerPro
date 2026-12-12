use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub const VALID_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "ts", "flv", "webm", "wmv", "m4v",
];

#[derive(Debug, Clone)]
pub struct VideoItem {
    pub file_path: PathBuf,
    pub file_name: String,
    pub file_size_bytes: u64,
}

#[derive(Debug, Default)]
pub struct VideoList {
    items: Vec<VideoItem>,
}

impl VideoList {
    pub fn new() -> Self {
        Self { items: Vec::new() }
    }

    pub fn items(&self) -> &[VideoItem] {
        &self.items
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&VideoItem> {
        self.items.get(index)
    }

    pub fn file_paths(&self) -> Vec<PathBuf> {
        self.items.iter().map(|i| i.file_path.clone()).collect()
    }

    pub fn total_size_bytes(&self) -> u64 {
        self.items.iter().map(|i| i.file_size_bytes).sum()
    }

    pub fn add_paths<I, P>(&mut self, paths: I) -> usize
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let mut seen: HashSet<String> = self
            .items
            .iter()
            .map(|item| {
                let c = fs::canonicalize(&item.file_path).unwrap_or_else(|_| item.file_path.clone());
                normalize_key(&strip_verbatim_prefix(c))
            })
            .collect();

        let mut added = 0;

        for raw_path in paths {
            let path = raw_path.as_ref();
            if !path.exists() {
                continue;
            }

            if path.is_dir() {
                let mut entries: Vec<PathBuf> = WalkDir::new(path)
                    .into_iter()
                    .filter_map(|e| e.ok())
                    .filter(|e| e.file_type().is_file())
                    .map(|e| e.into_path())
                    .collect();
                entries.sort();

                for entry in entries {
                    if self.try_push_file(&entry, &mut seen) {
                        added += 1;
                    }
                }
            } else if path.is_file() && self.try_push_file(path, &mut seen) {
                added += 1;
            }
        }

        added
    }

    fn try_push_file(&mut self, path: &Path, seen: &mut HashSet<String>) -> bool {
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase());

        let Some(ext) = ext else {
            return false;
        };

        if !VALID_EXTENSIONS.contains(&ext.as_str()) {
            return false;
        }

        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let key = normalize_key(&strip_verbatim_prefix(canonical.clone()));
        if !seen.insert(key) {
            return false;
        }

        // Preserve user's absolute path (e.g. mapped drive Z:\...) while stripping any \\?\ or \\?\UNC\ prefix.
        let clean_abs = if path.is_absolute() {
            strip_verbatim_prefix(path.to_path_buf())
        } else {
            strip_verbatim_prefix(canonical)
        };

        let file_name = clean_abs
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string();
        let file_size_bytes = fs::metadata(&clean_abs).map(|m| m.len()).unwrap_or(0);

        self.items.push(VideoItem {
            file_path: clean_abs,
            file_name,
            file_size_bytes,
        });
        true
    }

    pub fn remove(&mut self, index: usize) -> Option<VideoItem> {
        if index < self.items.len() {
            Some(self.items.remove(index))
        } else {
            None
        }
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn move_item(&mut self, from: usize, to: usize) -> bool {
        if from >= self.items.len() || to >= self.items.len() || from == to {
            return false;
        }
        let item = self.items.remove(from);
        self.items.insert(to, item);
        true
    }
}

fn normalize_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{unc}"));
    }
    if let Some(unc) = s.strip_prefix(r"\\?\unc\") {
        return PathBuf::from(format!(r"\\{unc}"));
    }
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        return PathBuf::from(stripped);
    }
    path
}

pub fn format_size(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1024.0 {
        format!("{:.2} GB", mb / 1024.0)
    } else {
        format!("{:.1} MB", mb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn deduplicates_and_filters_extensions() {
        let dir = tempfile::tempdir().unwrap();
        let mp4 = dir.path().join("clip1.mp4");
        let mkv = dir.path().join("clip2.MKV");
        let txt = dir.path().join("notes.txt");

        fs::File::create(&mp4).unwrap().write_all(b"1234").unwrap();
        fs::File::create(&mkv).unwrap().write_all(b"123456").unwrap();
        fs::File::create(&txt).unwrap().write_all(b"ignored").unwrap();

        let mut list = VideoList::new();
        assert_eq!(list.add_paths([dir.path()]), 2);
        assert_eq!(list.add_paths([&mp4]), 0);
        assert_eq!(list.len(), 2);
        assert_eq!(list.total_size_bytes(), 10);

        assert!(list.move_item(0, 1));
        assert_eq!(list.get(0).unwrap().file_name, "clip2.MKV");
        assert_eq!(list.get(1).unwrap().file_name, "clip1.mp4");
    }

    #[test]
    fn formats_sizes() {
        assert_eq!(format_size(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_size(2 * 1024 * 1024 * 1024), "2.00 GB");
    }

    #[test]
    fn strips_windows_verbatim_and_unc_prefixes() {
        assert_eq!(
            strip_verbatim_prefix(PathBuf::from(r"\\?\UNC\192.168.0.43\storage\clip.mkv")),
            PathBuf::from(r"\\192.168.0.43\storage\clip.mkv")
        );
        assert_eq!(
            strip_verbatim_prefix(PathBuf::from(r"\\?\C:\Videos\clip.mp4")),
            PathBuf::from(r"C:\Videos\clip.mp4")
        );
        assert_eq!(
            strip_verbatim_prefix(PathBuf::from(r"Z:\downloads\clip.mkv")),
            PathBuf::from(r"Z:\downloads\clip.mkv")
        );
    }
}
