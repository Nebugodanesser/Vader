//! Host preview renderer for the Vader UI.
//!
//! Usage:
//!   vader-ui-sim --iso-dir ~/Downloads --width 1920 --height 1080 \
//!                --select 0 --hover 2 --out preview.png
//!   vader-ui-sim --config esp/EFI/VADER/vader.cfg --width 1024 --height 768 \
//!                --out preview.png

use std::env;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use vader_ui::{Canvas, IsoEntry, Picker};
use vader_ui_core::{parse_theme_config, Key, Point, Size, Theme, UiEvent};
use vader_ui_text::TextEngine;

const JETBRAINS_MONO: &[u8] = include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf");

struct Options {
    width: u32,
    height: u32,
    out: PathBuf,
    iso_dir: PathBuf,
    select: Option<usize>,
    hover: Option<usize>,
    pointer: bool,
    hover_button: bool,
    empty: bool,
    config: Option<PathBuf>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            out: PathBuf::from("preview.png"),
            iso_dir: default_iso_dir(),
            select: Some(0),
            hover: Some(2),
            pointer: true,
            hover_button: false,
            empty: false,
            config: None,
        }
    }
}

fn default_iso_dir() -> PathBuf {
    match env::var_os("HOME") {
        Some(home) => Path::new(&home).join("Downloads"),
        None => PathBuf::from("."),
    }
}

fn parse_args() -> Result<Options, String> {
    let mut opts = Options::default();
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut next = |name: &str| -> Result<String, String> {
            args.next()
                .ok_or_else(|| format!("missing value for {name}"))
        };
        match arg.as_str() {
            "--width" => opts.width = next("--width")?.parse().map_err(|_| "bad --width")?,
            "--height" => opts.height = next("--height")?.parse().map_err(|_| "bad --height")?,
            "--out" => opts.out = PathBuf::from(next("--out")?),
            "--iso-dir" => opts.iso_dir = PathBuf::from(next("--iso-dir")?),
            "--config" => opts.config = Some(PathBuf::from(next("--config")?)),
            "--select" => {
                opts.select = match next("--select")?.as_str() {
                    "none" => None,
                    v => Some(v.parse().map_err(|_| "bad --select")?),
                }
            }
            "--hover" => {
                opts.hover = match next("--hover")?.as_str() {
                    "none" => None,
                    v => Some(v.parse().map_err(|_| "bad --hover")?),
                }
            }
            "--no-pointer" => opts.pointer = false,
            "--hover-button" => opts.hover_button = true,
            "--empty" => opts.empty = true,
            "--help" | "-h" => {
                println!(
                    "vader-ui-sim [--width N] [--height N] [--out FILE] [--iso-dir DIR]\n\
                     \x20             [--select N|none] [--hover SLOT|none] [--no-pointer]\n\
                     \x20             [--hover-button] [--empty]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(opts)
}

fn scan_isos(dir: &Path) -> Vec<IsoEntry> {
    let mut entries = Vec::new();
    let Ok(read_dir) = fs::read_dir(dir) else {
        return entries;
    };
    for item in read_dir.flatten() {
        let path = item.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.to_ascii_lowercase().ends_with(".iso") {
            continue;
        }
        let size = item.metadata().map(|m| m.len()).unwrap_or(0);
        entries.push(IsoEntry::new(name, size));
    }
    entries.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    entries
}

fn write_png(path: &Path, canvas: &Canvas) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
    }
    let file = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    let writer = BufWriter::new(file);
    let mut encoder = png::Encoder::new(writer, canvas.width(), canvas.height());
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut png_writer = encoder
        .write_header()
        .map_err(|e| format!("png header: {e}"))?;
    let mut bytes = Vec::with_capacity(canvas.pixels().len() * 4);
    for c in canvas.pixels() {
        bytes.extend_from_slice(&[c.r, c.g, c.b, 255]);
    }
    png_writer
        .write_image_data(&bytes)
        .map_err(|e| format!("png data: {e}"))?;
    Ok(())
}

fn run(opts: Options) -> Result<(), String> {
    let size = Size::new(opts.width, opts.height);
    let mut theme = Theme::vader();
    if let Some(path) = &opts.config {
        let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let parsed = parse_theme_config(&text, theme);
        theme = parsed.theme;
        for warning in &parsed.warnings {
            eprintln!("{}: {warning}", path.display());
        }
    }
    let mut text = TextEngine::new(JETBRAINS_MONO).map_err(|e| format!("font: {e:?}"))?;
    let entries = if opts.empty {
        Vec::new()
    } else {
        scan_isos(&opts.iso_dir)
    };
    let mut picker = Picker::new(entries);

    // Drive the widget through the same public event path as the UEFI app.
    if let Some(select) = opts.select {
        for _ in 0..select {
            picker.handle_event(UiEvent::Key(Key::Down), 0, size, &theme, &mut text);
        }
    }
    if opts.pointer {
        let target = if opts.hover_button {
            let layout = picker.layout(size, &theme, &text);
            Some(layout.boot_button.center())
        } else {
            opts.hover.map(|slot| {
                let layout = picker.layout(size, &theme, &text);
                let row = layout.row_rect(slot);
                Point::new(row.x + (row.width as f32 * 0.42) as i32, row.center().y)
            })
        };
        if let Some(p) = target {
            let _ = picker.handle_event(
                UiEvent::PointerMove { x: p.x, y: p.y },
                0,
                size,
                &theme,
                &mut text,
            );
        }
    }

    let mut canvas = Canvas::new(size);
    picker.render(&mut canvas, size, &theme, &mut text);
    write_png(&opts.out, &canvas)?;

    println!(
        "wrote {} ({}x{}, {} entries, {} selected)",
        opts.out.display(),
        opts.width,
        opts.height,
        picker.entries().len(),
        picker.selected_index().map_or(-1, |i| i as i32)
    );
    Ok(())
}

fn main() -> ExitCode {
    match parse_args().and_then(run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("vader-ui-sim: {err}");
            ExitCode::FAILURE
        }
    }
}
