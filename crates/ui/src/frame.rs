//! Spec 01, Rendering and backer boundary: the 320x480 RGB565 frame, in portrait.

use core::convert::Infallible;
use core::fmt;
use core::ops::ControlFlow;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use embedded_graphics::geometry::Dimensions;
use embedded_graphics::image::ImageDrawable;
use embedded_graphics::mono_font::MonoFont;
use embedded_graphics::pixelcolor::raw::{RawData, RawU16};
use embedded_graphics::pixelcolor::{BinaryColor, Rgb565, RgbColor};
use embedded_graphics::prelude::{DrawTarget, OriginDimensions, Pixel, Point, Size};
use embedded_graphics::primitives::Rectangle;
use embedded_graphics::text::{Alignment, Baseline};

use crate::camera::{PREVIEW_HEIGHT, PREVIEW_TOP, PREVIEW_WIDTH};
use crate::style::{AMOUNT_FONT, BODY_FONT, FIGURE_FONTS, HEADING_FONT, SMALL_FONT, SYMBOL_FONT};

pub const WIDTH: u32 = 320;
pub const HEIGHT: u32 = 480;
/// The pixels in a frame.
pub const PIXELS: usize = (WIDTH * HEIGHT) as usize;
const _: () = assert!(WIDTH <= u16::MAX as u32);
const _: () = assert!(HEIGHT <= u16::MAX as u32);

/// A rectangle inside the frame, its corners inclusive: `left <= right < WIDTH` and
/// `top <= bottom < HEIGHT`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Region {
    left: u16,
    top: u16,
    right: u16,
    bottom: u16,
}

impl Region {
    #[expect(clippy::cast_possible_truncation, reason = "WIDTH and HEIGHT fit u16")]
    pub(crate) const WHOLE: Self = Self {
        left: 0,
        top: 0,
        right: (WIDTH - 1) as u16,
        bottom: (HEIGHT - 1) as u16,
    };

    /// The rows the camera's preview fills.
    #[expect(clippy::cast_possible_truncation, reason = "inside the frame")]
    pub(crate) const PREVIEW: Self = Self {
        left: 0,
        top: PREVIEW_TOP as u16,
        right: (PREVIEW_WIDTH - 1) as u16,
        bottom: (PREVIEW_TOP + PREVIEW_HEIGHT - 1) as u16,
    };

    pub const fn left(self) -> u16 {
        self.left
    }

    pub const fn top(self) -> u16 {
        self.top
    }

    pub const fn right(self) -> u16 {
        self.right
    }

    pub const fn bottom(self) -> u16 {
        self.bottom
    }

    pub const fn width(self) -> u16 {
        self.right - self.left + 1
    }

    pub const fn height(self) -> u16 {
        self.bottom - self.top + 1
    }

    pub(crate) const fn from_bounds(left: u16, top: u16, right: u16, bottom: u16) -> Option<Self> {
        if left <= right && (right as u32) < WIDTH && top <= bottom && (bottom as u32) < HEIGHT {
            Some(Self {
                left,
                top,
                right,
                bottom,
            })
        } else {
            None
        }
    }

    /// The smallest region holding both.
    pub(crate) fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }
}

pub(crate) struct QrBlit<'a> {
    /// Row by row, `true` dark.
    pub colors: &'a [bool],
    pub dark: Rgb565,
    pub left: usize,
    pub light: Rgb565,
    pub modules: usize,
    pub quiet: usize,
    pub scale: usize,
    pub top: usize,
}

/// One screenful of pixels, row by row from the top left, as raw RGB565 `u16`s.
pub struct Frame {
    pixels: Box<[u16]>,
    qr_cache: Option<Box<crate::receive::QrCache>>,
}

impl Clone for Frame {
    fn clone(&self) -> Self {
        Self {
            pixels: self.pixels.clone(),
            qr_cache: None,
        }
    }
}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Frame")
            .field("pixels", &self.pixels)
            .finish_non_exhaustive()
    }
}

impl PartialEq for Frame {
    fn eq(&self, other: &Self) -> bool {
        self.pixels == other.pixels
    }
}

impl Eq for Frame {}

impl Frame {
    /// A black frame.
    pub fn new() -> Self {
        Self {
            pixels: vec![raw(Rgb565::BLACK); PIXELS].into_boxed_slice(),
            qr_cache: None,
        }
    }

    pub(crate) const fn take_qr_cache(&mut self) -> Option<Box<crate::receive::QrCache>> {
        self.qr_cache.take()
    }

    pub(crate) fn put_qr_cache(&mut self, cache: Option<Box<crate::receive::QrCache>>) {
        self.qr_cache = cache;
    }

    /// Blits a QR grid and its quiet zone into the frame, no-oping on out-of-bounds input.
    pub(crate) fn draw_qr(&mut self, blit: &QrBlit<'_>) {
        let Some(quiet_px) = blit.quiet.checked_mul(blit.scale) else {
            return;
        };
        let Some(body_px) = blit.modules.checked_mul(blit.scale) else {
            return;
        };
        let Some(side) = quiet_px
            .checked_mul(2)
            .and_then(|quiet| quiet.checked_add(body_px))
        else {
            return;
        };
        let Some(right) = blit.left.checked_add(side) else {
            return;
        };
        let Some(bottom) = blit.top.checked_add(side) else {
            return;
        };
        if blit.scale == 0
            || blit.modules == 0
            || right > WIDTH as usize
            || bottom > HEIGHT as usize
            || blit.colors.len() < blit.modules.saturating_mul(blit.modules)
        {
            return;
        }
        let dark_raw = raw(blit.dark);
        let light_raw = raw(blit.light);
        let (rows, _) = self.pixels.as_chunks_mut::<{ WIDTH as usize }>();
        let Some(band) = rows.get_mut(blit.top..bottom) else {
            return;
        };
        let Some((top_quiet, rest)) = band.split_at_mut_checked(quiet_px) else {
            return;
        };
        top_quiet
            .iter_mut()
            .filter_map(|row| row.get_mut(blit.left..right))
            .for_each(|span| span.fill(light_raw));
        let Some((body_rows, bottom_quiet)) = rest.split_at_mut_checked(body_px) else {
            return;
        };
        body_rows
            .chunks_exact_mut(blit.scale)
            .zip(blit.colors.chunks_exact(blit.modules))
            .for_each(|(row_band, module_row)| {
                let Some((first_row, dup_rows)) = row_band.split_first_mut() else {
                    return;
                };
                let Some(first_span) = first_row.get_mut(blit.left..right) else {
                    return;
                };
                first_span.fill(light_raw);
                module_row.chunk_by(|a, b| a == b).fold(quiet_px, |x, run| {
                    let px = run.len() * blit.scale;
                    if run.first() == Some(&true)
                        && let Some(dark_span) = first_span.get_mut(x..x + px)
                    {
                        dark_span.fill(dark_raw);
                    }
                    x + px
                });
                dup_rows
                    .iter_mut()
                    .filter_map(|dup| dup.get_mut(blit.left..right))
                    .for_each(|dup_span| dup_span.copy_from_slice(first_span));
            });
        bottom_quiet
            .iter_mut()
            .filter_map(|row| row.get_mut(blit.left..right))
            .for_each(|span| span.fill(light_raw));
    }

    pub fn pixels(&self) -> impl ExactSizeIterator<Item = Rgb565> + DoubleEndedIterator + '_ {
        self.pixels.iter().copied().map(pixel)
    }

    pub fn raw_pixels(&self) -> &[u16] {
        &self.pixels
    }

    /// Takes `from`'s pixels, allocating nothing.
    pub fn copy_from(&mut self, from: &Self) {
        self.pixels.copy_from_slice(&from.pixels);
    }

    /// Rotates rows `top..bottom` by 180 degrees in place.
    pub(crate) fn rotate_180_rows(&mut self, top: u32, bottom: u32) {
        let bottom = bottom.min(HEIGHT);
        if top < bottom {
            let start = (top * WIDTH) as usize;
            let end = (bottom * WIDTH) as usize;
            if let Some(band) = self.pixels.get_mut(start..end) {
                band.reverse();
            }
        }
    }

    /// Writes packed RGB565 grayscale pixels for `luma` rows starting at `top`, clipping to the
    /// frame.
    pub fn blit_luma_rows(&mut self, top: usize, luma: &[u8]) {
        let start = top.saturating_mul(WIDTH as usize);
        let Some(dst) = self.pixels.get_mut(start..) else {
            return;
        };
        dst.iter_mut()
            .zip(luma.iter().copied())
            .for_each(|(pixel, y)| {
                *pixel = crate::camera::luma_to_rgb565(y);
            });
    }

    /// The smallest region holding every pixel that differs from `sent`'s, if any does.
    pub fn changed(&self, sent: &Self) -> Option<Region> {
        self.rows()
            .zip(sent.rows())
            .zip(0..)
            .filter_map(|((row, was), y)| {
                if row == was {
                    return None;
                }
                let differs = |(now, was): (&u16, &u16)| now != was;
                let left = row.iter().zip(was).position(differs)?;
                let right = row.iter().zip(was).rposition(differs)?;
                #[expect(clippy::cast_possible_truncation, reason = "below WIDTH")]
                Some(Region {
                    left: left as u16,
                    top: y,
                    right: right as u16,
                    bottom: y,
                })
            })
            .reduce(Region::union)
    }

    /// The pixels inside `region`, row by row from its top left.
    #[cfg(test)]
    pub(crate) fn pixels_in(&self, region: Region) -> impl Iterator<Item = Rgb565> + '_ {
        let columns = usize::from(region.left)..=usize::from(region.right);
        self.rows()
            .skip(usize::from(region.top))
            .take(usize::from(region.bottom - region.top) + 1)
            .flat_map(move |row| {
                row.get(columns.clone())
                    .unwrap_or_default()
                    .iter()
                    .copied()
                    .map(pixel)
            })
    }

    /// Streams `region`'s RGB565 pixels into caller-provided big-endian byte buffers.
    pub(crate) fn be_packer(&self, region: Region) -> BePacker<'_> {
        BePacker::new(&self.pixels, region)
    }

    /// Draws text as `embedded-graphics`'s `Text` with a transparent `MonoTextStyle` does.
    pub(crate) fn draw_text(
        &mut self,
        text: &str,
        font: &MonoFont<'_>,
        color: Rgb565,
        at: Point,
        alignment: Alignment,
        baseline: Baseline,
    ) {
        let size = font.character_size;
        if size.width == 0 || size.height == 0 || font.image.size().width < size.width {
            return;
        }
        let advance = size.width + font.character_spacing;
        let baseline_offset = match baseline {
            Baseline::Alphabetic => font.baseline,
            Baseline::Bottom => size.height - 1,
            Baseline::Middle => (size.height - 1) / 2,
            Baseline::Top => 0,
        };
        let mut pen = Pen::new(font, raw(color));
        let tops = (at.y - baseline_offset.cast_signed()..).step_by(size.height as usize);
        for (line, top) in text.split('\n').zip(tops) {
            if top >= HEIGHT.cast_signed() || top + size.height.cast_signed() <= 0 {
                continue;
            }
            // A trailing '\r' is not drawn but does count towards the aligned width.
            let chars = u32::try_from(line.chars().count()).unwrap_or(u32::MAX);
            let width = chars
                .saturating_mul(advance)
                .saturating_sub(font.character_spacing)
                .cast_signed();
            let left = match alignment {
                Alignment::Center => at.x - (width - 1) / 2,
                Alignment::Left => at.x,
                Alignment::Right => at.x - (width - 1),
            };
            line.strip_suffix('\r')
                .unwrap_or(line)
                .chars()
                .zip((left..).step_by(advance as usize))
                .take_while(|&(_, x)| x < WIDTH.cast_signed())
                .filter(|&(_, x)| x + size.width.cast_signed() > 0)
                .for_each(|(ch, x)| pen.draw(self, ch, Point::new(x, top)));
        }
    }

    /// Sets the pixels `rows` has bits for, bit 0 being the column at `at`.
    fn blit_mask(&mut self, rows: &[u16], width: u32, at: Point, color: u16) {
        let height = u32::try_from(rows.len()).unwrap_or(u32::MAX);
        let Some(clipped) = self.clip(&Rectangle::new(at, Size::new(width, height))) else {
            return;
        };
        let columns = clipped.x..clipped.x.saturating_add(clipped.width);
        self.rows_mut()
            .skip(clipped.y)
            .zip(rows.iter().skip(clipped.skip_top))
            .for_each(|(row, &bits)| {
                let Some(span) = row.get_mut(columns.clone()) else {
                    return;
                };
                let mut mask = bits >> clipped.skip_left;
                while mask != 0 {
                    let Some(slot) = span.get_mut(mask.trailing_zeros() as usize) else {
                        break;
                    };
                    *slot = color;
                    mask &= mask - 1;
                }
            });
    }

    fn rows(&self) -> impl Iterator<Item = &[u16; WIDTH as usize]> {
        self.pixels.as_chunks().0.iter()
    }

    fn rows_mut(&mut self) -> impl Iterator<Item = &mut [u16; WIDTH as usize]> {
        self.pixels.as_chunks_mut().0.iter_mut()
    }

    fn clip(&self, area: &Rectangle) -> Option<Clipped> {
        let clipped = area.intersection(&self.bounding_box());
        if clipped.is_zero_sized() {
            return None;
        }
        Some(Clipped {
            height: usize::try_from(clipped.size.height).ok()?,
            skip_left: usize::try_from(clipped.top_left.x.abs_diff(area.top_left.x)).ok()?,
            skip_top: usize::try_from(clipped.top_left.y.abs_diff(area.top_left.y)).ok()?,
            width: usize::try_from(clipped.size.width).ok()?,
            x: usize::try_from(clipped.top_left.x).ok()?,
            y: usize::try_from(clipped.top_left.y).ok()?,
        })
    }

    fn index(point: Point) -> Option<usize> {
        let x = u32::try_from(point.x).ok().filter(|x| *x < WIDTH)?;
        let y = u32::try_from(point.y).ok().filter(|y| *y < HEIGHT)?;
        usize::try_from(y * WIDTH + x).ok()
    }
}

/// Cursor that packs a [`Region`]'s raw RGB565 pixels into big-endian byte chunks for SPI DMA.
#[derive(Clone, Debug)]
pub struct BePacker<'a> {
    col: usize,
    pixels: &'a [u16],
    remaining_rows: usize,
    row_start: usize,
    row_width: usize,
}

impl<'a> BePacker<'a> {
    fn new(pixels: &'a [u16], region: Region) -> Self {
        let width = usize::from(region.width());
        let height = usize::from(region.height());
        let left = usize::from(region.left);
        let top = usize::from(region.top);
        let stride = WIDTH as usize;
        if width == stride {
            Self {
                col: 0,
                pixels,
                remaining_rows: 1,
                row_start: top * stride,
                row_width: height * stride,
            }
        } else {
            Self {
                col: 0,
                pixels,
                remaining_rows: height,
                row_start: top * stride + left,
                row_width: width,
            }
        }
    }

    /// Packs as many whole pixels as fit into `dst` (at least 2 bytes), returning bytes written.
    /// Returns `0` once all pixels in the region have been packed.
    pub fn fill(&mut self, dst: &mut [u8]) -> usize {
        let (mut dst_pairs, _) = dst.as_chunks_mut::<2>();
        let mut written_pixels = 0;
        while self.remaining_rows > 0 && !dst_pairs.is_empty() {
            let row_left = self.row_width - self.col;
            let count = row_left.min(dst_pairs.len());
            let start = self.row_start + self.col;
            let Some(src) = self.pixels.get(start..start + count) else {
                self.remaining_rows = 0;
                break;
            };
            let (out, rest) = dst_pairs.split_at_mut(count);
            for (slot, &px) in out.iter_mut().zip(src) {
                *slot = px.to_be_bytes();
            }
            dst_pairs = rest;
            written_pixels += count;
            self.col += count;
            if self.col == self.row_width {
                self.col = 0;
                self.row_start += WIDTH as usize;
                self.remaining_rows -= 1;
            }
        }
        written_pixels * 2
    }
}

/// The fonts `style.rs` names, each once.
const CACHED_FONTS: [&MonoFont<'static>; 6] = [
    SMALL_FONT,
    BODY_FONT,
    HEADING_FONT,
    AMOUNT_FONT,
    FIGURE_FONTS[0],
    SYMBOL_FONT,
];
/// Glyph indices cached per font: `ProFont`'s whole mapping.
const CACHED_GLYPHS: usize = 96;
// A cached row is a u16 and a font's populated bits a u128.
const _: () = {
    assert!(CACHED_GLYPHS <= u128::BITS as usize);
    let mut fonts: &[&MonoFont<'_>] = &CACHED_FONTS;
    while let [font, rest @ ..] = fonts {
        assert!(font.character_size.width <= u16::BITS);
        fonts = rest;
    }
};

/// The cached fonts' glyphs as one bit per pixel, filled as each is first drawn.
struct FontAtlas {
    populated: [u128; CACHED_FONTS.len()],
    /// Over ESP-IDF's 16 KiB internal-RAM malloc threshold, so it lands in PSRAM.
    slab: Box<[u16]>,
}

impl FontAtlas {
    fn lock() -> MutexGuard<'static, Self> {
        static ATLAS: OnceLock<Mutex<FontAtlas>> = OnceLock::new();
        ATLAS
            .get_or_init(|| Mutex::new(Self::new()))
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn new() -> Self {
        let rows: usize = CACHED_FONTS.iter().map(|font| glyph_height(font)).sum();
        Self {
            populated: [0; CACHED_FONTS.len()],
            slab: vec![0; rows * CACHED_GLYPHS].into_boxed_slice(),
        }
    }

    /// The rows of glyph `index` of `CACHED_FONTS[font]`, if it is one the slab holds.
    fn glyph(&mut self, font: usize, index: usize) -> Option<&[u16]> {
        if index >= CACHED_GLYPHS {
            return None;
        }
        let face = CACHED_FONTS.get(font)?;
        let before: usize = CACHED_FONTS
            .iter()
            .take(font)
            .map(|f| glyph_height(f))
            .sum();
        let height = glyph_height(face);
        let start = before * CACHED_GLYPHS + index * height;
        let rows = self.slab.get_mut(start..start + height)?;
        let populated = self.populated.get_mut(font)?;
        if *populated & (1 << index) == 0 {
            rows.fill(0);
            let mut mask = GlyphMask {
                rows,
                size: face.character_size,
            };
            let Ok(()) = face
                .image
                .draw_sub_image(&mut mask, &glyph_area(face, index));
            // Only a whole glyph is marked: a poisoned lock is reused.
            *populated |= 1 << index;
        }
        self.slab.get(start..start + height)
    }
}

fn glyph_height(font: &MonoFont<'_>) -> usize {
    font.character_size.height as usize
}

/// Where glyph `index` lies in `font`'s image, which is at least one glyph wide.
fn glyph_area(font: &MonoFont<'_>, index: usize) -> Rectangle {
    let size = font.character_size;
    let per_row = font.image.size().width / size.width;
    let index = u32::try_from(index).unwrap_or(0);
    let at = Point::new(
        (index % per_row * size.width).cast_signed(),
        (index / per_row * size.height).cast_signed(),
    );
    Rectangle::new(at, size)
}

/// One `draw_text` call's font and colour, holding the atlas if the font is cached.
struct Pen<'a, 'f> {
    cached: Option<(usize, MutexGuard<'static, FontAtlas>)>,
    color: u16,
    font: &'a MonoFont<'f>,
}

impl<'a, 'f> Pen<'a, 'f> {
    fn new(font: &'a MonoFont<'f>, color: u16) -> Self {
        // The slab holds only image pixels, so the image and glyph size identify a font.
        let cached = CACHED_FONTS
            .iter()
            .position(|known| {
                known.character_size == font.character_size && known.image == font.image
            })
            .map(|index| (index, FontAtlas::lock()));
        Self {
            cached,
            color,
            font,
        }
    }

    fn draw(&mut self, frame: &mut Frame, ch: char, at: Point) {
        let index = self.font.glyph_mapping.index(ch);
        let cached = self
            .cached
            .as_mut()
            .and_then(|(font, atlas)| atlas.glyph(*font, index));
        if let Some(rows) = cached {
            frame.blit_mask(rows, self.font.character_size.width, at, self.color);
        } else {
            let mut blitter = GlyphBlitter {
                color: self.color,
                frame,
                origin: at,
            };
            let Ok(()) = self
                .font
                .image
                .draw_sub_image(&mut blitter, &glyph_area(self.font, index));
        }
    }
}

struct GlyphMask<'a> {
    rows: &'a mut [u16],
    size: Size,
}

impl OriginDimensions for GlyphMask<'_> {
    fn size(&self) -> Size {
        self.size
    }
}

impl DrawTarget for GlyphMask<'_> {
    type Color = BinaryColor;
    type Error = Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(point, bit) in pixels {
            if bit.is_on()
                && let Ok(y) = usize::try_from(point.y)
                && let Some(row) = self.rows.get_mut(y)
                && let Ok(x) = u32::try_from(point.x)
            {
                *row |= 1_u16.checked_shl(x).unwrap_or(0);
            }
        }
        Ok(())
    }
}

/// Draws a glyph the atlas does not hold straight into the frame.
struct GlyphBlitter<'a> {
    color: u16,
    frame: &'a mut Frame,
    origin: Point,
}

impl OriginDimensions for GlyphBlitter<'_> {
    fn size(&self) -> Size {
        Size::new(WIDTH, HEIGHT)
    }
}

impl DrawTarget for GlyphBlitter<'_> {
    type Color = BinaryColor;
    type Error = Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        let color = pixel(self.color);
        let origin = self.origin;
        self.frame.draw_iter(
            pixels
                .into_iter()
                .filter(|Pixel(_, bit)| bit.is_on())
                .map(|Pixel(point, _)| Pixel(origin + point, color)),
        )
    }
}

struct Clipped {
    height: usize,
    skip_left: usize,
    skip_top: usize,
    width: usize,
    x: usize,
    y: usize,
}

#[inline]
fn raw(color: Rgb565) -> u16 {
    // Without these arms, RawU16::from keeps Frame::clear from lowering to memset without LTO.
    match color {
        Rgb565::BLACK => 0,
        Rgb565::WHITE => u16::MAX,
        other => RawU16::from(other).into_inner(),
    }
}

#[inline]
fn pixel(raw: u16) -> Rgb565 {
    Rgb565::from(RawU16::new(raw))
}

impl TryFrom<Vec<u16>> for Frame {
    type Error = Vec<u16>;

    /// The raw RGB565 pixels, row by row, if there are exactly a frame's worth.
    fn try_from(pixels: Vec<u16>) -> Result<Self, Self::Error> {
        if pixels.len() == PIXELS {
            Ok(Self {
                pixels: pixels.into_boxed_slice(),
                qr_cache: None,
            })
        } else {
            Err(pixels)
        }
    }
}

impl Default for Frame {
    fn default() -> Self {
        Self::new()
    }
}

impl OriginDimensions for Frame {
    fn size(&self) -> Size {
        Size::new(WIDTH, HEIGHT)
    }
}

impl DrawTarget for Frame {
    type Color = Rgb565;
    type Error = Infallible;

    /// Pixels outside the frame are clipped.
    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        pixels
            .into_iter()
            .filter_map(|Pixel(point, color)| Some((Self::index(point)?, raw(color))))
            .for_each(|(index, color)| {
                if let Some(pixel) = self.pixels.get_mut(index) {
                    *pixel = color;
                }
            });
        Ok(())
    }

    fn fill_contiguous<I>(&mut self, area: &Rectangle, colors: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Self::Color>,
    {
        let Some(clipped) = self.clip(area) else {
            return Ok(());
        };
        let Ok(area_width) = usize::try_from(area.size.width) else {
            return Ok(());
        };
        let skip_right = area_width
            .saturating_sub(clipped.skip_left)
            .saturating_sub(clipped.width);
        let mut colors = colors.into_iter();
        if let Some(skip) = clipped.skip_top.checked_mul(area_width) {
            if skip > 0 && colors.nth(skip - 1).is_none() {
                return Ok(());
            }
        } else if (0..clipped.skip_top).any(|_| colors.nth(area_width - 1).is_none()) {
            return Ok(());
        }
        let columns = clipped.x..clipped.x.saturating_add(clipped.width);
        let _ = self
            .rows_mut()
            .skip(clipped.y)
            .take(clipped.height)
            .try_for_each(|row| {
                if clipped.skip_left > 0 && colors.nth(clipped.skip_left - 1).is_none() {
                    return ControlFlow::Break(());
                }
                let Some(span) = row.get_mut(columns.clone()) else {
                    return ControlFlow::Break(());
                };
                let written = span
                    .iter_mut()
                    .zip(&mut colors)
                    .fold(0, |count, (slot, color)| {
                        *slot = raw(color);
                        count + 1
                    });
                if written < clipped.width {
                    return ControlFlow::Break(());
                }
                if skip_right > 0 && colors.nth(skip_right - 1).is_none() {
                    return ControlFlow::Break(());
                }
                ControlFlow::Continue(())
            });
        Ok(())
    }

    fn fill_solid(&mut self, area: &Rectangle, color: Self::Color) -> Result<(), Self::Error> {
        let Some(clipped) = self.clip(area) else {
            return Ok(());
        };
        let color = raw(color);
        let columns = clipped.x..clipped.x.saturating_add(clipped.width);
        self.rows_mut()
            .skip(clipped.y)
            .take(clipped.height)
            .for_each(|row| {
                if let Some(span) = row.get_mut(columns.clone()) {
                    span.fill(color);
                }
            });
        Ok(())
    }

    fn clear(&mut self, color: Self::Color) -> Result<(), Self::Error> {
        self.pixels.fill(raw(color));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixels_outside_the_frame_are_clipped() {
        let mut frame = Frame::new();
        let Ok(()) = frame.draw_iter(
            [
                Point::new(-1, 0),
                Point::new(0, -1),
                Point::new(320, 0),
                Point::new(0, 480),
            ]
            .map(|point| Pixel(point, Rgb565::WHITE)),
        );
        assert_eq!(frame, Frame::new());
    }

    fn with(points: &[Point]) -> Frame {
        let mut frame = Frame::new();
        let Ok(()) = frame.draw_iter(points.iter().map(|&point| Pixel(point, Rgb565::WHITE)));
        frame
    }

    #[test]
    fn a_frame_unchanged_has_no_changed_region() {
        assert_eq!(Frame::new().changed(&Frame::new()), None);
    }

    #[test]
    fn the_changed_region_is_the_smallest_holding_every_change() {
        let frame = with(&[Point::new(30, 5), Point::new(10, 7), Point::new(20, 9)]);
        assert_eq!(
            frame.changed(&Frame::new()),
            Some(Region {
                left: 10,
                top: 5,
                right: 30,
                bottom: 9
            })
        );
    }

    #[test]
    fn a_change_in_a_corner_reaches_the_frames_edge() {
        let corner = Point::new((WIDTH - 1).cast_signed(), (HEIGHT - 1).cast_signed());
        let frame = with(&[Point::zero(), corner]);
        assert_eq!(frame.changed(&Frame::new()), Some(Region::WHOLE));
    }

    #[test]
    fn a_regions_dimensions_include_both_edges() {
        assert_eq!((Region::WHOLE.width(), Region::WHOLE.height()), (320, 480));
        let single = Region {
            left: 10,
            top: 20,
            right: 10,
            bottom: 20,
        };
        assert_eq!((single.width(), single.height()), (1, 1));
    }

    #[test]
    fn the_pixels_in_a_region_are_its_rows_left_to_right() {
        let frame = with(&[Point::new(2, 1), Point::new(1, 2)]);
        let region = Region {
            left: 1,
            top: 1,
            right: 2,
            bottom: 2,
        };
        let (black, white) = (Rgb565::BLACK, Rgb565::WHITE);
        assert_eq!(
            frame.pixels_in(region).collect::<Vec<_>>(),
            [black, white, white, black]
        );
    }

    #[test]
    fn the_whole_frames_pixels_are_all_of_them() {
        let frame = with(&[Point::new(5, 5)]);
        assert!(frame.pixels_in(Region::WHOLE).eq(frame.pixels()));
    }

    #[test]
    fn pixels_land_row_by_row() {
        let mut frame = Frame::new();
        let Ok(()) = frame.draw_iter([Pixel(Point::new(2, 1), Rgb565::WHITE)]);
        assert_eq!(
            frame.pixels().position(|pixel| pixel == Rgb565::WHITE),
            Some(322)
        );
    }

    #[test]
    fn draw_text_matches_embedded_graphics() {
        use embedded_graphics::Drawable;
        use embedded_graphics::mono_font::MonoTextStyle;
        use embedded_graphics::mono_font::ascii::FONT_6X9;
        use embedded_graphics::text::{Text, TextStyleBuilder};

        // The six cached fonts and one that is not.
        let fonts = CACHED_FONTS.into_iter().chain([&FONT_6X9]);
        let texts = [
            "",
            "tender 1,234 sat ?%",
            "\u{7f}",
            "a\u{a0}b",
            "\u{2603}",
            "café-guest",
            "A\nBC",
            "A\r\nBC\r\n",
        ];
        let points = [
            Point::new(12, 30),
            Point::new(160, 240),
            Point::new(-5, -3),
            Point::new(315, 475),
        ];
        for font in fonts {
            for alignment in [Alignment::Left, Alignment::Center, Alignment::Right] {
                for baseline in [
                    Baseline::Alphabetic,
                    Baseline::Bottom,
                    Baseline::Middle,
                    Baseline::Top,
                ] {
                    for (at, text) in points.iter().flat_map(|&at| texts.map(|text| (at, text))) {
                        let mut fast = Frame::new();
                        let mut reference = Frame::new();
                        fast.draw_text(text, font, Rgb565::RED, at, alignment, baseline);
                        let style = TextStyleBuilder::new()
                            .alignment(alignment)
                            .baseline(baseline)
                            .build();
                        let character = MonoTextStyle::new(font, Rgb565::RED);
                        let Ok(_) =
                            Text::with_text_style(text, at, character, style).draw(&mut reference);
                        assert_eq!(
                            fast, reference,
                            "{text:?} {:?} {alignment:?} {baseline:?} {at:?}",
                            font.character_size
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_font_atlas_is_large_enough_to_land_in_psram() {
        let bytes = size_of_val(&*FontAtlas::new().slab);
        assert_eq!(bytes, 21_888);
        assert!(bytes > 16 * 1024);
    }

    #[test]
    fn fill_solid_matches_draw_iter_across_clipping_and_empty_areas() {
        use embedded_graphics::primitives::PointsIter;

        let areas = [
            Rectangle::new(Point::new(10, 20), Size::new(15, 7)),
            Rectangle::new(Point::new(-3, -2), Size::new(6, 5)),
            Rectangle::new(Point::new(317, 476), Size::new(10, 10)),
            Rectangle::new(Point::new(-4, -4), Size::new(328, 488)),
            Rectangle::new(Point::new(-10, -10), Size::new(5, 5)),
            Rectangle::new(Point::new(320, 0), Size::new(5, 5)),
            Rectangle::new(Point::new(0, 480), Size::new(5, 5)),
            Rectangle::new(Point::new(5, 5), Size::new(0, 10)),
            Rectangle::new(Point::new(5, 5), Size::new(10, 0)),
        ];
        for area in areas {
            let mut fast = Frame::new();
            let mut reference = Frame::new();
            let Ok(()) = fast.fill_solid(&area, Rgb565::RED);
            let Ok(()) = reference.draw_iter(area.points().map(|p| Pixel(p, Rgb565::RED)));
            assert_eq!(fast, reference, "area {area:?}");
        }
    }

    #[test]
    fn fill_contiguous_matches_draw_iter_across_clipping_and_short_iterators() {
        use embedded_graphics::primitives::PointsIter;

        let palette = (0_u32..).map(|i| {
            Rgb565::new(
                (i % 32) as u8,
                ((i / 32) % 64) as u8,
                ((i / 2048) % 32) as u8,
            )
        });
        let cases = [
            (Rectangle::new(Point::new(10, 20), Size::new(12, 8)), 100),
            (Rectangle::new(Point::new(-3, -2), Size::new(7, 6)), 100),
            (Rectangle::new(Point::new(316, 477), Size::new(8, 7)), 100),
            (
                Rectangle::new(Point::new(-2, -1), Size::new(324, 482)),
                200_000,
            ),
            (Rectangle::new(Point::new(-10, 0), Size::new(5, 5)), 100),
            (Rectangle::new(Point::new(320, 480), Size::new(5, 5)), 100),
            (Rectangle::new(Point::new(5, 5), Size::new(0, 4)), 100),
            (Rectangle::new(Point::new(0, -3), Size::new(10, 6)), 15),
            (Rectangle::new(Point::new(-2, 0), Size::new(8, 3)), 13),
            (Rectangle::new(Point::new(318, 0), Size::new(5, 2)), 7),
        ];
        for (area, limit) in cases {
            let mut fast = Frame::new();
            let mut reference = Frame::new();
            let Ok(()) = fast.fill_contiguous(&area, palette.clone().take(limit));
            let Ok(()) = reference.draw_iter(
                area.points()
                    .zip(palette.clone().take(limit))
                    .map(|(p, c)| Pixel(p, c)),
            );
            assert_eq!(fast, reference, "area {area:?}, limit {limit}");
        }
    }

    #[test]
    fn rotate_180_rows_flips_only_the_requested_band() {
        let mut frame = Frame::new();
        let top = 41u32;
        let bottom = 420u32;
        let header = Rgb565::new(31, 0, 0);
        let corner = Rgb565::new(0, 63, 0);
        let footer = Rgb565::new(0, 0, 31);
        let Ok(()) = frame.draw_iter([
            Pixel(Point::new(5, 10), header),
            Pixel(Point::new(7, top.cast_signed() + 3), corner),
            Pixel(Point::new(12, bottom.cast_signed() + 5), footer),
        ]);

        frame.rotate_180_rows(top, bottom);

        let at = |x: u32, y: u32| frame.pixels[(y * WIDTH + x) as usize];
        assert_eq!(at(5, 10), RawU16::from(header).into_inner());
        assert_eq!(at(12, bottom + 5), RawU16::from(footer).into_inner());
        assert_eq!(at(7, top + 3), RawU16::from(Rgb565::BLACK).into_inner());
        assert_eq!(
            at(WIDTH - 1 - 7, bottom - 1 - 3),
            RawU16::from(corner).into_inner()
        );
    }
}
