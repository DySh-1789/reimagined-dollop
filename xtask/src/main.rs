use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

const USAGE: &str = "usage: cargo xtask <fixtures [--force] | bench-replay>";

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("fixtures") => {
            let force = args.any(|a| a == "--force");
            generate_fixtures(force)
        }
        Some("bench-replay") => {
            if let Some(extra) = args.next() {
                bail!(
                    "unexpected argument for bench-replay: {extra}
{USAGE}"
                );
            }
            bench_replay()
        }
        Some(other) => {
            bail!("unknown xtask subcommand: {other}\n{USAGE}")
        }
        None => bail!("missing subcommand\n{USAGE}"),
    }
}

fn workspace_root() -> Result<PathBuf> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .map(Path::to_path_buf)
        .context("failed to locate workspace root")
}

fn fixtures_dir(root: &Path) -> PathBuf {
    root.join("target").join("fixtures")
}

fn run_ffmpeg(args: &[&str]) -> Result<()> {
    let status = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .status()
        .context("failed to invoke `ffmpeg` (is ffmpeg installed and on PATH?)")?;
    if !status.success() {
        bail!("ffmpeg exited with status {status} for args: {args:?}");
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum FixtureVideoEncoder {
    Libx264,
    Libopenh264,
    H264Mf,
    Mpeg4,
}

impl FixtureVideoEncoder {
    fn video_args(self, crf: &str, long_gop: bool) -> Vec<String> {
        let mut args = match self {
            Self::Libx264 => vec![
                "-c:v".into(),
                "libx264".into(),
                "-preset".into(),
                "ultrafast".into(),
                "-crf".into(),
                crf.into(),
            ],
            Self::Libopenh264 => vec![
                "-c:v".into(),
                "libopenh264".into(),
                "-b:v".into(),
                "1M".into(),
            ],
            Self::H264Mf => vec!["-c:v".into(), "h264_mf".into(), "-b:v".into(), "1M".into()],
            Self::Mpeg4 => vec!["-c:v".into(), "mpeg4".into(), "-q:v".into(), "4".into()],
        };
        if long_gop {
            args.extend(["-g".into(), "120".into()]);
            if matches!(self, Self::Libx264) {
                args.extend([
                    "-keyint_min".into(),
                    "120".into(),
                    "-sc_threshold".into(),
                    "0".into(),
                ]);
            }
        }
        args
    }
}

fn detect_video_encoder() -> Result<FixtureVideoEncoder> {
    let output = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .context("failed to query ffmpeg encoders")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut available = Vec::new();
    for line in stdout.lines() {
        let mut cols = line.split_whitespace();
        if let (Some(flags), Some(name)) = (cols.next(), cols.next())
            && flags.starts_with('V')
        {
            available.push(name);
        }
    }
    if available.contains(&"libx264") {
        Ok(FixtureVideoEncoder::Libx264)
    } else if available.contains(&"libopenh264") {
        Ok(FixtureVideoEncoder::Libopenh264)
    } else if available.contains(&"h264_mf") {
        Ok(FixtureVideoEncoder::H264Mf)
    } else if available.contains(&"mpeg4") {
        Ok(FixtureVideoEncoder::Mpeg4)
    } else {
        bail!(
            "no supported video encoder found in ffmpeg (`libx264`, `libopenh264`, `h264_mf`, `mpeg4`)"
        )
    }
}

fn generate_fixtures(force: bool) -> Result<()> {
    let root = workspace_root()?;
    let dir = fixtures_dir(&root);
    std::fs::create_dir_all(&dir)?;
    let enc = detect_video_encoder()?;

    let mut red_args: Vec<String> = vec![
        "-f",
        "lavfi",
        "-i",
        "color=c=red:s=320x180:r=30:d=3",
        "-f",
        "lavfi",
        "-i",
        "sine=f=440:r=44100:d=3",
        "-vf",
        "format=yuv420p",
        "-af",
        "aformat=channel_layouts=stereo",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    red_args.extend(enc.video_args("18", false));
    red_args.extend(
        [
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-shortest",
        ]
        .into_iter()
        .map(String::from),
    );

    let mut blue_args: Vec<String> = vec![
        "-f",
        "lavfi",
        "-i",
        "color=c=blue:s=320x180:r=30:d=3",
        "-f",
        "lavfi",
        "-i",
        "sine=f=660:r=48000:d=3",
        "-vf",
        "format=yuv420p",
        "-af",
        "aformat=channel_layouts=stereo",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    blue_args.extend(enc.video_args("18", false));
    blue_args.extend(
        [
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-shortest",
        ]
        .into_iter()
        .map(String::from),
    );

    let mut bars_args: Vec<String> = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=320x180:r=60:d=2",
        "-f",
        "lavfi",
        "-i",
        "sine=f=520:r=48000:d=2",
        "-vf",
        "format=yuv420p",
        "-af",
        "aformat=channel_layouts=stereo",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    bars_args.extend(enc.video_args("20", false));
    bars_args.extend(
        [
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-shortest",
        ]
        .into_iter()
        .map(String::from),
    );

    let mut vfr_args: Vec<String> = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=320x180:r=25:d=2",
        "-vf",
        "setpts='if(lt(N,20), N/20/TB, (1.0 + (N-20)/30)/TB)',format=yuv420p",
        "-fps_mode",
        "vfr",
        "-video_track_timescale",
        "90000",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    vfr_args.extend(enc.video_args("22", false));
    vfr_args.push("-an".into());

    let mut rot_args: Vec<String> = vec![
        "-noautorotate",
        "-display_rotation",
        "90",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=320x180:r=30:d=1.5",
        "-vf",
        "format=yuv420p",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    rot_args.extend(enc.video_args("22", false));
    rot_args.push("-an".into());

    let mut long_gop_args: Vec<String> = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=320x180:r=30:d=4",
        "-vf",
        "format=yuv420p",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    long_gop_args.extend(enc.video_args("22", true));
    long_gop_args.push("-an".into());

    let tasks: Vec<(&str, Vec<String>)> = vec![
        ("clip_red_30fps.mp4", red_args),
        ("clip_blue_30fps.mp4", blue_args),
        ("clip_bars_60fps.mp4", bars_args),
        ("clip_vfr.mp4", vfr_args),
        ("clip_rotated90.mp4", rot_args),
        ("clip_long_gop.mp4", long_gop_args),
        (
            "music_44k.wav",
            vec![
                "-f",
                "lavfi",
                "-i",
                "sine=f=330:r=44100:d=6",
                "-af",
                "aformat=channel_layouts=stereo",
                "-c:a",
                "pcm_s16le",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
        ),
        (
            "photo.png",
            vec![
                "-f",
                "lavfi",
                "-i",
                "color=c=green:s=320x180:d=1",
                "-frames:v",
                "1",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
        ),
    ];

    for (name, mut cmd_args) in tasks {
        let out_path = dir.join(name);
        if out_path.exists() && !force {
            println!("skipping existing {}", out_path.display());
            continue;
        }
        println!("generating {}", out_path.display());
        cmd_args.push(out_path.to_string_lossy().into_owned());
        let refs: Vec<&str> = cmd_args.iter().map(String::as_str).collect();
        run_ffmpeg(&refs)?;
    }

    println!("all fixtures ready in {}", dir.display());
    Ok(())
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

fn bench_replay() -> Result<()> {
    let root = workspace_root()?;
    let dir = fixtures_dir(&root);
    if !dir.is_dir() {
        bail!(
            "fixtures directory not found: {} (run `cargo xtask fixtures` first)",
            dir.display()
        );
    }

    let start = Instant::now();
    let mut files: Vec<(String, u64)> = Vec::new();
    for entry in std::fs::read_dir(&dir)
        .with_context(|| format!("failed to read fixtures directory: {}", dir.display()))?
    {
        let entry = entry.with_context(|| {
            format!(
                "failed to read entry in fixtures directory: {}",
                dir.display()
            )
        })?;
        let path = entry.path();
        let meta = std::fs::metadata(&path)
            .with_context(|| format!("failed to stat fixture file: {}", path.display()))?;
        if meta.is_file() {
            let name = entry.file_name().to_string_lossy().into_owned();
            files.push((name, meta.len()));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    let total_bytes: u64 = files.iter().map(|(_, size)| *size).sum();

    let rel_dir = dir
        .strip_prefix(&root)
        .unwrap_or(&dir)
        .to_string_lossy()
        .replace('\\', "/");

    println!("{{");
    println!("  \"fixtures_dir\": \"{}\",", json_escape(&rel_dir));
    println!("  \"file_count\": {},", files.len());
    println!("  \"total_bytes\": {total_bytes},");
    println!("  \"elapsed_ms\": {elapsed_ms:.3},");
    println!("  \"files\": [");
    for (idx, (name, size)) in files.iter().enumerate() {
        let comma = if idx + 1 < files.len() { "," } else { "" };
        println!(
            "    {{ \"name\": \"{}\", \"size_bytes\": {size} }}{comma}",
            json_escape(name)
        );
    }
    println!("  ]");
    println!("}}");
    Ok(())
}
