//! Local offline storage manager for originals, thumbnails, temp files, and exported PDFs.

use crate::error::{AsapError, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Summary of disk usage across app-owned directories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StorageUsage {
    pub originals_bytes: u64,
    pub thumbnails_bytes: u64,
    pub temp_bytes: u64,
    pub pdfs_bytes: u64,
}

impl StorageUsage {
    pub fn total_bytes(&self) -> u64 {
        self.originals_bytes + self.thumbnails_bytes + self.temp_bytes + self.pdfs_bytes
    }
}

/// Manages local file layout under the app's private data directory.
#[derive(Debug, Clone)]
pub struct StorageManager {
    root: PathBuf,
}

impl StorageManager {
    /// Creates a storage manager rooted at `root` and ensures required subdirectories exist.
    pub fn new(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        let manager = Self { root };
        manager.ensure_dirs()?;
        Ok(manager)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn originals_dir(&self) -> PathBuf {
        self.root.join("originals")
    }

    pub fn thumbnails_dir(&self) -> PathBuf {
        self.root.join("thumbnails")
    }

    pub fn temp_dir(&self) -> PathBuf {
        self.root.join("temp")
    }

    pub fn pdfs_dir(&self) -> PathBuf {
        self.root.join("pdfs")
    }

    pub fn settings_path(&self) -> PathBuf {
        self.root.join("settings.json")
    }

    pub fn documents_index_path(&self) -> PathBuf {
        self.root.join("documents.json")
    }

    pub fn original_path(&self, page_id: &str, ext: &str) -> PathBuf {
        self.originals_dir().join(format!("{page_id}.{ext}"))
    }

    pub fn thumbnail_path(&self, page_id: &str) -> PathBuf {
        self.thumbnails_dir().join(format!("{page_id}.jpg"))
    }

    pub fn pdf_path(&self, filename: &str) -> PathBuf {
        let safe_name = sanitize_filename(filename);
        let with_ext = if safe_name.to_lowercase().ends_with(".pdf") {
            safe_name
        } else {
            format!("{safe_name}.pdf")
        };
        self.pdfs_dir().join(with_ext)
    }

    /// Ensures all app directories exist on disk.
    pub fn ensure_dirs(&self) -> Result<()> {
        for dir in [
            self.originals_dir(),
            self.thumbnails_dir(),
            self.temp_dir(),
            self.pdfs_dir(),
        ] {
            std::fs::create_dir_all(&dir).map_err(|e| AsapError::io(&dir, e))?;
        }
        Ok(())
    }

    /// Computes total storage used by each subdirectory.
    pub fn calculate_usage(&self) -> Result<StorageUsage> {
        Ok(StorageUsage {
            originals_bytes: dir_size(&self.originals_dir())?,
            thumbnails_bytes: dir_size(&self.thumbnails_dir())?,
            temp_bytes: dir_size(&self.temp_dir())?,
            pdfs_bytes: dir_size(&self.pdfs_dir())?,
        })
    }

    /// Removes all temporary files created during processing/export.
    /// Returns the number of bytes freed.
    pub fn cleanup_temp(&self) -> Result<u64> {
        let temp = self.temp_dir();
        let freed = dir_size(&temp)?;
        if temp.exists() {
            std::fs::remove_dir_all(&temp).map_err(|e| AsapError::io(&temp, e))?;
        }
        std::fs::create_dir_all(&temp).map_err(|e| AsapError::io(&temp, e))?;
        Ok(freed)
    }

    /// Lists saved PDF files sorted by modification time (newest first).
    pub fn list_saved_pdfs(&self) -> Result<Vec<PathBuf>> {
        let dir = self.pdfs_dir();
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut entries: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
        for entry in std::fs::read_dir(&dir).map_err(|e| AsapError::io(&dir, e))? {
            let entry = entry.map_err(|e| AsapError::io(&dir, e))?;
            let path = entry.path();
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
            {
                let modified = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                entries.push((modified, path));
            }
        }
        entries.sort_by(|a, b| b.0.cmp(&a.0));
        Ok(entries.into_iter().map(|(_, p)| p).collect())
    }

    /// Deletes a saved PDF file inside the app's `pdfs/` directory.
    pub fn delete_pdf(&self, path: &Path) -> Result<()> {
        if path.exists() {
            std::fs::remove_file(path).map_err(|e| AsapError::io(path, e))?;
        }
        Ok(())
    }

    /// Renames a saved PDF file inside `pdfs/` safely, returning the new path.
    pub fn rename_pdf(&self, path: &Path, new_name: &str) -> Result<PathBuf> {
        if !path.exists() {
            return Err(AsapError::io(
                path,
                std::io::Error::new(std::io::ErrorKind::NotFound, "PDF file not found"),
            ));
        }
        let target = self.pdf_path(new_name);
        if target == path {
            return Ok(target);
        }
        if target.exists() {
            return Err(AsapError::io(
                &target,
                std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "A PDF with that name already exists",
                ),
            ));
        }
        std::fs::rename(path, &target).map_err(|e| AsapError::io(&target, e))?;
        Ok(target)
    }
}

/// Formats a byte count into a human-readable string (e.g. `1.42 MB`).
pub fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Strips path separators and unsafe characters from user-supplied filenames.
pub fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim_matches('.').trim();
    if trimmed.is_empty() {
        "document".to_string()
    } else {
        trimmed.to_string()
    }
}

fn dir_size(path: &Path) -> Result<u64> {
    if !path.exists() {
        return Ok(0);
    }
    let mut total = 0u64;
    for entry in std::fs::read_dir(path).map_err(|e| AsapError::io(path, e))? {
        let entry = entry.map_err(|e| AsapError::io(path, e))?;
        let meta = entry.metadata().map_err(|e| AsapError::io(entry.path(), e))?;
        if meta.is_dir() {
            total += dir_size(&entry.path())?;
        } else {
            total += meta.len();
        }
    }
    Ok(total)
}
