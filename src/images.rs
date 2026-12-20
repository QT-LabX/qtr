//! Safe image attachment validation and staging (`/image`, v0.10.0).
//!
//! Images are staged outside the target Git repository under `<state_dir>/attachments/`
//! (never dirtying the worktree), validated by extension, size cap, AND magic bytes so
//! arbitrary text/secret files cannot be disguised as images.
//! - Codex Lead receives native `-i / --image <path>` argv flags.
//! - AGY-Lead & sub-agents receive the exact staged file path in prompt context.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::error::{RunnerError, StopKind};
use crate::platform::{open_private_write, set_private_dir_permissions};
use crate::state::make_run_id;

pub const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024; // 10 MiB
pub const MAX_ATTACHED_IMAGES: usize = 5;

#[derive(Debug, Clone)]
pub struct AttachedImage {
    pub staged_path: PathBuf,
    pub file_name: String,
    pub mime: &'static str,
    pub size_bytes: u64,
}

/// Cleans drag-and-drop paths pasted into terminals (strips surrounding quotes and `\ ` escapes).
pub fn parse_image_path_input(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    let unquoted = if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].to_string()
    } else if !trimmed.contains('\\') || cfg!(windows) {
        trimmed.to_string()
    } else {
        trimmed
            .replace("\\ ", " ")
            .replace("\\(", "(")
            .replace("\\)", ")")
    };
    PathBuf::from(unquoted)
}

/// Validates file existence, extension, size cap, and magic bytes, then copies into
/// `<state_dir>/attachments/` (`0600` on Unix) so the target repo stays clean.
pub fn validate_and_stage_image(
    raw_path: &str,
    state_dir: &Path,
) -> Result<AttachedImage, RunnerError> {
    let source = parse_image_path_input(raw_path);
    if !source.exists() {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!("image file not found: {}", source.display()),
        ));
    }
    let meta = fs::metadata(&source).map_err(|e| {
        RunnerError::new(
            StopKind::IoError,
            format!("cannot read image metadata {}: {e}", source.display()),
        )
    })?;
    if !meta.is_file() {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!("image path is not a regular file: {}", source.display()),
        ));
    }
    let size_bytes = meta.len();
    if size_bytes == 0 {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            "image file is empty (0 bytes)",
        ));
    }
    if size_bytes > MAX_IMAGE_BYTES {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!(
                "image is too large ({} bytes; max {} MiB)",
                size_bytes,
                MAX_IMAGE_BYTES / (1024 * 1024)
            ),
        ));
    }

    let ext = source
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let expected_mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        other => {
            return Err(RunnerError::new(
                StopKind::ConfigError,
                format!(
                    "unsupported image extension '.{other}' (allowed: png, jpg, jpeg, webp, gif)"
                ),
            ));
        }
    };

    let mut header = [0u8; 16];
    let mut f = File::open(&source).map_err(|e| {
        RunnerError::new(
            StopKind::IoError,
            format!("cannot open image {}: {e}", source.display()),
        )
    })?;
    let read_n = f.read(&mut header).map_err(|e| {
        RunnerError::new(
            StopKind::IoError,
            format!("cannot read image header {}: {e}", source.display()),
        )
    })?;
    let detected = detect_image_mime(&header[..read_n]).ok_or_else(|| {
        RunnerError::new(
            StopKind::ConfigError,
            "file contents do not match a valid image signature (png/jpg/webp/gif)",
        )
    })?;
    if detected != expected_mime {
        return Err(RunnerError::new(
            StopKind::ConfigError,
            format!("image content ({detected}) does not match extension '.{ext}'"),
        ));
    }

    let orig_name = source
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("image.png");
    let safe_name: String = orig_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();

    let attach_dir = state_dir.join("attachments");
    fs::create_dir_all(&attach_dir).map_err(|e| {
        RunnerError::new(
            StopKind::IoError,
            format!("create attachments dir {}: {e}", attach_dir.display()),
        )
    })?;
    set_private_dir_permissions(&attach_dir);

    let staged_path = attach_dir.join(format!("{}-{safe_name}", make_run_id()));
    let bytes = fs::read(&source).map_err(|e| {
        RunnerError::new(
            StopKind::IoError,
            format!("read image {}: {e}", source.display()),
        )
    })?;
    let mut dst = open_private_write(&staged_path, true).map_err(|e| {
        RunnerError::new(
            StopKind::IoError,
            format!("stage image {}: {e}", staged_path.display()),
        )
    })?;
    dst.write_all(&bytes).map_err(|e| {
        RunnerError::new(
            StopKind::IoError,
            format!("write staged image {}: {e}", staged_path.display()),
        )
    })?;
    let _ = dst.flush();

    Ok(AttachedImage {
        staged_path,
        file_name: orig_name.to_string(),
        mime: detected,
        size_bytes,
    })
}

/// Removes staged temporary image files cleanly from `<state_dir>/attachments/`.
pub fn clear_staged_images(images: &mut Vec<AttachedImage>) {
    for img in images.drain(..) {
        let _ = fs::remove_file(&img.staged_path);
    }
}

/// Formats image metadata and staged paths for prompt injection (used by AGY & fallback CLIs).
pub fn format_image_prompt_section(images: &[AttachedImage]) -> String {
    if images.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\n\nAttached Owner Image(s) (validated local copies outside the repo; inspect visually if your CLI/model supports reading image files):\n",
    );
    for (idx, img) in images.iter().enumerate() {
        out.push_str(&format!(
            "- [IMG-{}] {} ({}, {} bytes) -> `{}`\n",
            idx + 1,
            img.file_name,
            img.mime,
            img.size_bytes,
            img.staged_path.display()
        ));
    }
    out
}

pub fn detect_image_mime(header: &[u8]) -> Option<&'static str> {
    if header.len() >= 8 && header[..8] == [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a] {
        return Some("image/png");
    }
    if header.len() >= 3 && header[..3] == [0xff, 0xd8, 0xff] {
        return Some("image/jpeg");
    }
    if header.len() >= 6 && (&header[..6] == b"GIF87a" || &header[..6] == b"GIF89a") {
        return Some("image/gif");
    }
    if header.len() >= 12 && &header[..4] == b"RIFF" && &header[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_magic_bytes_stages_and_clears_safely() {
        let dir = std::env::temp_dir().join(format!(
            "qtr-img-test-{}-{}",
            std::process::id(),
            make_run_id()
        ));
        let state = dir.join("state");
        fs::create_dir_all(&dir).unwrap();

        // Real minimal PNG header + bytes
        let valid_png = dir.join("shot.png");
        fs::write(
            &valid_png,
            [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0],
        )
        .unwrap();

        let quoted = format!("'{}'", valid_png.display());
        let staged = validate_and_stage_image(&quoted, &state).unwrap();
        assert_eq!(staged.mime, "image/png");
        assert!(staged.staged_path.exists());
        let section = format_image_prompt_section(std::slice::from_ref(&staged));
        assert!(section.contains("[IMG-1] shot.png"));

        // Text file disguised as .png MUST be rejected!
        let fake_png = dir.join("fake.png");
        fs::write(&fake_png, b"API_KEY=sk-secret-not-an-image").unwrap();
        assert!(validate_and_stage_image(fake_png.to_str().unwrap(), &state).is_err());

        let mut list = vec![staged];
        let staged_path = list[0].staged_path.clone();
        clear_staged_images(&mut list);
        assert!(!staged_path.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
