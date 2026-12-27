use super::*;
use axum::{
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::Engine;
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::unix::fs::OpenOptionsExt,
};

const MAX: u64 = 32 << 20;
pub type Tickets = parking_lot::Mutex<HashMap<String, (i64, PathBuf)>>;

fn file(path: &Path) -> Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = f.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= MAX,
        "use a regular video file up to 32 MiB"
    );
    Ok(f)
}
pub(crate) fn name(v: &Video, i: usize) -> Result<String> {
    let path = Path::new(&v.path);
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    ensure!(
        path.is_absolute() && matches!(ext.as_str(), "mp4" | "webm"),
        "use an absolute .mp4 or .webm path"
    );
    Ok(format!("video-{i}.{ext}"))
}
pub fn copy_videos(dir: &Path, videos: &[Video]) -> Result<()> {
    copy_clips(dir, videos.iter(), 64)
}

pub fn copy_question_videos(dir: &Path, q: &questions::Question) -> Result<()> {
    copy_clips(dir, q.all_videos(), 128)
}

fn copy_clips<'a>(dir: &Path, videos: impl Iterator<Item = &'a Video>, limit_mib: u64) -> Result<()> {
    let mut videos = videos.peekable();
    if videos.peek().is_none() {
        return Ok(());
    }
    crate::paths::ensure_private_dir(dir)?;
    let mut total = 0;
    for (i, v) in videos.enumerate() {
        let dest = name(v, i)?;
        let mut bytes = Vec::new();
        file(Path::new(&v.path))?
            .take(MAX + 1)
            .read_to_end(&mut bytes)?;
        total += bytes.len() as u64;
        ensure!(
            bytes.len() as u64 <= MAX && total <= limit_mib << 20,
            "use up to 32 MiB per clip and {limit_mib} MiB per card"
        );
        ensure!(
            if dest.ends_with(".mp4") {
                bytes.len() >= 12 && &bytes[4..8] == b"ftyp"
            } else {
                bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3])
                    && bytes[..bytes.len().min(4096)]
                        .windows(4)
                        .any(|w| w == b"webm")
            },
            "video content does not match its extension"
        );
        crate::paths::write_private(&dir.join(dest), &bytes)?;
    }
    Ok(())
}

pub(super) fn store(
    hub: &Hub,
    c: &Card,
    old: Option<&Card>,
    pictures: bool,
    videos: bool,
) -> Result<()> {
    let f = &c.fields;
    if f.pictures.is_empty() && f.extra.videos.is_empty() {
        return Ok(());
    }
    let root = hub.store().card_dir(c.id);
    crate::paths::ensure_private_dir(&root)?;
    let staging = tempfile::tempdir_in(&root)?;
    let dir = staging.path();
    let keep = |name: String| -> Result<()> {
        fs::hard_link(
            old.context("missing previous card")?.dir(hub).join(&name),
            dir.join(name),
        )?;
        Ok(())
    };
    let mut total = 0;
    for (i, p) in f.pictures.iter().enumerate() {
        let dest = questions::picture_file(i, p);
        if !pictures {
            keep(dest)?;
            continue;
        }
        ensure!(
            !fs::symlink_metadata(&p.path)?.is_symlink(),
            "use a regular picture file"
        );
        let (_, bytes) = crate::panel_apps::read_image(Path::new("/"), &p.path)?;
        total += bytes.len();
        ensure!(total <= prs::MAX_CARD_BYTES, "use up to 24 MiB of pictures");
        crate::paths::write_private(&dir.join(dest), &bytes)?;
    }
    if videos {
        copy_videos(dir, &f.extra.videos)?
    } else {
        for (i, v) in f.extra.videos.iter().enumerate() {
            keep(name(v, i)?)?
        }
    }
    fs::rename(dir, c.dir(hub))?;
    Ok(())
}
pub(super) fn picture(hub: &Hub, c: &Card, i: usize) -> Result<Value> {
    let pic = c.fields.pictures.get(i).context("missing picture")?;
    let (mime, bytes) =
        crate::panel_apps::read_image(&c.dir(hub), &questions::picture_file(i, pic))?;
    Ok(
        json!({"src":format!("data:{mime};base64,{}",base64::engine::general_purpose::STANDARD.encode(bytes)),"caption":pic.caption}),
    )
}

// A video element cannot attach an Authorization header. Grant access to one immutable
// file, never the desktop credential. Repeated requests let the native player seek.
pub(super) fn ticket(hub: &Hub, args: &Value) -> Result<Value> {
    let id = id(args)?;
    let i = index(args)?;
    let (dir, file_name) = match args["kind"].as_str() {
        Some("card") => {
            let c = hub.store().card(id)?;
            ensure!(c.status != "writing", "card not ready");
            (c.dir(hub), name(c.fields.extra.videos.get(i).context("missing clip")?, i)?)
        }
        Some("pr") => {
            let p = hub.store().pr(id)?.context("unknown PR")?;
            ensure!(
                p.rewrite.writing.is_none() && args["post"] == p.post,
                "check the current post"
            );
            (hub.store().pr_dir(id).join(p.post.to_string()), name(p.extra.videos.get(i).context("missing clip")?, i)?)
        }
        Some("question") => {
            let q = hub.store().question(id)?.context("unknown question")?;
            ensure!(q.rewrite.writing.is_none(), "question not ready");
            (hub.store().question_dir(id), name(q.all_videos().nth(i).context("missing clip")?, i)?)
        }
        _ => bail!("unknown kind"),
    };
    let path = dir.join(file_name);
    let key = crate::paths::random_token();
    let mut tickets = hub.video_tickets.lock();
    tickets.retain(|_, (end, _)| *end > now_ms());
    ensure!(tickets.len() < 4096, "too many video requests");
    tickets.insert(key.clone(), (now_ms() + 3600000, path));
    Ok(json!({"url":format!("/api/cards/video/{key}")}))
}
fn range(s: &str, len: u64) -> Option<(u64, u64)> {
    let (a, b) = s.strip_prefix("bytes=")?.split_once('-')?;
    let end = len.checked_sub(1)?;
    if a.is_empty() {
        let n = b.parse::<u64>().ok()?;
        return (n > 0).then_some((len.saturating_sub(n), end));
    }
    let start = a.parse::<u64>().ok()?;
    let stop = if b.is_empty() {
        end
    } else {
        end.min(b.parse().ok()?)
    };
    (start <= stop).then_some((start, stop))
}
pub fn video(hub: &Hub, key: &str, requested: Option<&str>) -> Result<Response> {
    let path = hub
        .video_tickets
        .lock()
        .get(key)
        .filter(|(end, _)| *end > now_ms())
        .context("expired")?
        .1
        .clone();
    let mut f = file(&path)?;
    let len = f.metadata()?.len();
    ensure!(len > 0, "empty clip");
    let mut response = Response::builder()
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "private, no-store")
        .header("Cross-Origin-Resource-Policy", "same-origin")
        .header("X-Content-Type-Options", "nosniff")
        .header(
            header::CONTENT_TYPE,
            if path.extension().is_some_and(|s| s == "mp4") {
                "video/mp4"
            } else {
                "video/webm"
            },
        );
    let (start, end) = if let Some(s) = requested {
        let Some((start, end)) = range(s, len) else {
            return Ok((
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{len}"))],
            )
                .into_response());
        };
        response = response
            .status(206)
            .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{len}"));
        (start, end)
    } else {
        (0, len - 1)
    };
    f.seek(SeekFrom::Start(start))?;
    let mut bytes = vec![0; (end - start + 1) as usize];
    f.read_exact(&mut bytes)?;
    Ok(response.body(bytes.into())?)
}
