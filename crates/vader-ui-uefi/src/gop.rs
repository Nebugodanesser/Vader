//! Graphics Output Protocol framebuffer backend.
//!
//! Selects the highest-resolution linear-framebuffer mode and blits the
//! software RGBA [`Canvas`] into the firmware framebuffer with the right pixel
//! layout (RGB, BGR or bitmask).

use alloc::vec::Vec;
use core::result::Result;
use uefi::boot;
use uefi::proto::console::gop::{GraphicsOutput, Mode, PixelBitmask, PixelFormat};
use vader_ui::Canvas;
use vader_ui_core::Size;

/// Errors produced while initializing or updating the display.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RenderError {
    /// No Graphics Output Protocol instance was found.
    NoGraphicsOutput,
    /// Every advertised mode is unsupported for direct framebuffer output.
    NoUsableMode,
    /// UEFI returned an error.
    Uefi(uefi::Status),
}

impl From<uefi::Error> for RenderError {
    fn from(err: uefi::Error) -> Self {
        RenderError::Uefi(err.status())
    }
}

#[derive(Copy, Clone, Debug)]
enum Layout {
    Rgb,
    Bgr,
    Bitmask(PixelBitmask),
}

/// Owns the GOP protocol and selected mode, and converts software canvases
/// into the hardware framebuffer.
pub struct GopRenderer {
    gop: boot::ScopedProtocol<GraphicsOutput>,
    layout: Layout,
    width: u32,
    height: u32,
    stride: usize,
}

impl GopRenderer {
    /// Open the first GOP device and switch to its largest usable mode.
    pub fn new() -> Result<Self, RenderError> {
        let handles = boot::find_handles::<GraphicsOutput>()?;
        let mut best: Option<(usize, Mode, Layout)> = None;
        let mut chosen_handle = None;

        for &handle in handles.iter() {
            let gop = match boot::open_protocol_exclusive::<GraphicsOutput>(handle) {
                Ok(gop) => gop,
                Err(_) => continue,
            };
            for mode in gop.modes() {
                let info = mode.info();
                let layout = match info.pixel_format() {
                    PixelFormat::Rgb => Layout::Rgb,
                    PixelFormat::Bgr => Layout::Bgr,
                    PixelFormat::Bitmask => match info.pixel_bitmask() {
                        Some(mask) => Layout::Bitmask(mask),
                        None => continue,
                    },
                    PixelFormat::BltOnly => continue,
                };
                let (w, h) = info.resolution();
                let area = w * h;
                let better = match &best {
                    None => true,
                    Some((best_area, best_mode, _)) => {
                        let (bw, _) = best_mode.info().resolution();
                        area > *best_area || (area == *best_area && w > bw)
                    }
                };
                if better {
                    best = Some((area, mode, layout));
                    chosen_handle = Some(handle);
                }
            }
        }

        let handle = chosen_handle.ok_or(RenderError::NoGraphicsOutput)?;
        let (_, mode, _) = best.ok_or(RenderError::NoUsableMode)?;
        let mut gop = boot::open_protocol_exclusive::<GraphicsOutput>(handle)?;
        gop.set_mode(&mode)?;
        let info = gop.current_mode_info();
        let (width, height) = info.resolution();
        let layout = match info.pixel_format() {
            PixelFormat::Rgb => Layout::Rgb,
            PixelFormat::Bgr => Layout::Bgr,
            PixelFormat::Bitmask => match info.pixel_bitmask() {
                Some(mask) => Layout::Bitmask(mask),
                None => return Err(RenderError::NoUsableMode),
            },
            PixelFormat::BltOnly => return Err(RenderError::NoUsableMode),
        };
        let _ = &mut gop;
        let stride = info.stride();
        Ok(Self {
            gop,
            layout,
            width: width as u32,
            height: height as u32,
            stride,
        })
    }

    /// Framebuffer dimensions in pixels.
    pub fn size(&self) -> Size {
        Size::new(self.width, self.height)
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Copy a canvas into the framebuffer. The canvas must match [`Self::size`].
    pub fn present(&mut self, canvas: &Canvas) -> Result<(), RenderError> {
        if canvas.width() != self.width || canvas.height() != self.height {
            return Err(RenderError::NoUsableMode);
        }
        let stride = self.stride;
        let width = self.width as usize;
        let height = self.height as usize;
        let layout = self.layout;
        let pixels = canvas.pixels();

        // Build one row at a time in the framebuffer's native 32-bit layout.
        let mut row = Vec::with_capacity(stride);
        row.resize(stride, 0u32);
        let mut fb = self.gop.frame_buffer();
        let base = fb.as_mut_ptr();
        let fb_bytes = fb.size();

        for y in 0..height {
            let src_row = &pixels[y * width..(y + 1) * width];
            match layout {
                Layout::Rgb => {
                    for (dst, c) in row.iter_mut().zip(src_row.iter()) {
                        *dst = (c.r as u32) | ((c.g as u32) << 8) | ((c.b as u32) << 16);
                    }
                    for dst in row.iter_mut().skip(width) {
                        *dst = 0;
                    }
                }
                Layout::Bgr => {
                    for (dst, c) in row.iter_mut().zip(src_row.iter()) {
                        *dst = (c.b as u32) | ((c.g as u32) << 8) | ((c.r as u32) << 16);
                    }
                    for dst in row.iter_mut().skip(width) {
                        *dst = 0;
                    }
                }
                Layout::Bitmask(mask) => {
                    for (dst, c) in row.iter_mut().zip(src_row.iter()) {
                        let r = pack_channel(c.r, mask.red);
                        let g = pack_channel(c.g, mask.green);
                        let b = pack_channel(c.b, mask.blue);
                        *dst = r | g | b;
                    }
                    for dst in row.iter_mut().skip(width) {
                        *dst = 0;
                    }
                }
            }
            let row_offset = y * stride * 4;
            if row_offset + stride * 4 > fb_bytes {
                break;
            }
            // SAFETY: the offset and length were bounds-checked against the
            // framebuffer size, and `base` comes from the GOP framebuffer.
            unsafe {
                let dst = base.add(row_offset).cast::<u32>();
                for (i, value) in row.iter().enumerate() {
                    dst.add(i).write_volatile(*value);
                }
            }
        }
        Ok(())
    }
}

fn pack_channel(value: u8, mask: u32) -> u32 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = mask.count_ones().min(8);
    let max = (1u32 << bits) - 1;
    let scaled = (value as u32 * max + 127) / 255;
    (scaled << shift) & mask
}
