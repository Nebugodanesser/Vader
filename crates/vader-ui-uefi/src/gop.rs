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
    Bitmask(PixelBitmask, usize),
}

impl Layout {
    fn from_pixel_format(format: PixelFormat, bitmask: Option<PixelBitmask>) -> Option<Self> {
        match format {
            PixelFormat::Rgb => Some(Layout::Rgb),
            PixelFormat::Bgr => Some(Layout::Bgr),
            PixelFormat::Bitmask => {
                let mask = bitmask?;
                Some(Layout::Bitmask(mask, bitmask_bytes(mask)))
            }
            PixelFormat::BltOnly => None,
        }
    }

    fn bytes_per_pixel(self) -> usize {
        match self {
            Layout::Rgb | Layout::Bgr => 4,
            Layout::Bitmask(_, bytes) => bytes,
        }
    }

    /// Pack one RGBA pixel into the framebuffer's native integer value.
    fn pack(self, c: vader_ui_core::Color) -> u32 {
        match self {
            Layout::Rgb => (c.r as u32) | ((c.g as u32) << 8) | ((c.b as u32) << 16),
            Layout::Bgr => (c.b as u32) | ((c.g as u32) << 8) | ((c.r as u32) << 16),
            Layout::Bitmask(mask, _) => {
                pack_channel(c.r, mask.red)
                    | pack_channel(c.g, mask.green)
                    | pack_channel(c.b, mask.blue)
            }
        }
    }
}

/// Bytes occupied by one pixel in a bitmask format.
///
/// Firmware commonly uses bitmask formats for packed 16-bit (RGB565) and
/// 24-bit (BGR888) scanlines, not just 32-bit pixels, so derive the pixel
/// width from the highest bit present in the color masks.
fn bitmask_bytes(mask: PixelBitmask) -> usize {
    let combined = mask.red | mask.green | mask.blue | mask.reserved;
    let bits = 32 - combined.leading_zeros();
    (((bits as usize) + 7) / 8).clamp(1, 4)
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
                let Some(layout) =
                    Layout::from_pixel_format(info.pixel_format(), info.pixel_bitmask())
                else {
                    continue;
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
        let layout = Layout::from_pixel_format(info.pixel_format(), info.pixel_bitmask())
            .ok_or(RenderError::NoUsableMode)?;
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
        let pixel_bytes = layout.bytes_per_pixel();
        let row_bytes = stride
            .checked_mul(pixel_bytes)
            .ok_or(RenderError::NoUsableMode)?;
        if stride < width {
            return Err(RenderError::NoUsableMode);
        }
        let pixels = canvas.pixels();
        let mut fb = self.gop.frame_buffer();
        let base = fb.as_mut_ptr();
        let fb_bytes = fb.size();

        // Fast path for the usual 32-bpp framebuffer: pack pixels into a u32
        // row buffer and copy each scanline with one memcpy. This avoids a
        // per-pixel to_le_bytes/copy_from_slice sequence on every redraw.
        if pixel_bytes == 4 {
            let mask = match layout {
                Layout::Bitmask(mask, _) => Some(mask),
                _ => None,
            };
            let mut row = Vec::new();
            row.resize(stride, 0u32);
            for y in 0..height {
                if stride > width {
                    row[width..].fill(0);
                }
                let src_row = &pixels[y * width..(y + 1) * width];
                match layout {
                    Layout::Rgb => {
                        for (dst, c) in row.iter_mut().zip(src_row) {
                            *dst = (c.r as u32) | ((c.g as u32) << 8) | ((c.b as u32) << 16);
                        }
                    }
                    Layout::Bgr => {
                        for (dst, c) in row.iter_mut().zip(src_row) {
                            *dst = (c.b as u32) | ((c.g as u32) << 8) | ((c.r as u32) << 16);
                        }
                    }
                    Layout::Bitmask(_, _) => {
                        let mask = mask.expect("bitmask layout has masks");
                        for (dst, c) in row.iter_mut().zip(src_row) {
                            *dst = pack_channel(c.r, mask.red)
                                | pack_channel(c.g, mask.green)
                                | pack_channel(c.b, mask.blue);
                        }
                    }
                }
                let row_offset = y.checked_mul(row_bytes).ok_or(RenderError::NoUsableMode)?;
                if row_offset + row_bytes > fb_bytes {
                    break;
                }
                // SAFETY: the offset and length were bounds-checked against the
                // framebuffer size, and `base` comes from the GOP framebuffer.
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        row.as_ptr().cast::<u8>(),
                        base.add(row_offset),
                        row_bytes,
                    );
                }
            }
            return Ok(());
        }

        // Build one row at a time in the framebuffer's native pixel layout.
        let mut row = Vec::new();
        row.resize(row_bytes, 0u8);
        for y in 0..height {
            row.fill(0);
            let src_row = &pixels[y * width..(y + 1) * width];
            for (x, c) in src_row.iter().enumerate() {
                let packed = layout.pack(*c).to_le_bytes();
                let start = x * pixel_bytes;
                row[start..start + pixel_bytes].copy_from_slice(&packed[..pixel_bytes]);
            }
            let row_offset = y.checked_mul(row_bytes).ok_or(RenderError::NoUsableMode)?;
            if row_offset + row_bytes > fb_bytes {
                break;
            }
            // SAFETY: the offset and length were bounds-checked against the
            // framebuffer size, and `base` comes from the GOP framebuffer.
            unsafe {
                core::ptr::copy_nonoverlapping(row.as_ptr(), base.add(row_offset), row_bytes);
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
