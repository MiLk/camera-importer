//! Reading, orienting and shrinking JPEGs, and carrying their EXIF block over.

use fast_image_resize::images::Image as FirImage;
use fast_image_resize::{PixelType, ResizeOptions, Resizer};
use image::codecs::jpeg::JpegEncoder;
use image::metadata::Orientation;
use image::{DynamicImage, ExtendedColorType, ImageEncoder, ImageFormat, RgbImage};

const EXIF_HEADER: &[u8] = b"Exif\0\0";
const TAG_ORIENTATION: u16 = 0x0112;
const TAG_DATE_TIME: u16 = 0x0132;
const TAG_EXIF_IFD: u16 = 0x8769;
const TAG_PIXEL_WIDTH: u16 = 0xa002;
const TAG_PIXEL_HEIGHT: u16 = 0xa003;
const TAG_THUMB_OFFSET: u16 = 0x0201;
const TAG_THUMB_LENGTH: u16 = 0x0202;
const TYPE_SHORT: u16 = 3;
const TYPE_LONG: u16 = 4;

/// The TIFF data inside the file's EXIF segment, if it has one.
fn find_tiff(jpeg: &[u8]) -> Option<&[u8]> {
    if jpeg.get(..2)? != [0xff, 0xd8] {
        return None;
    }
    let mut pos = 2;
    loop {
        let head = jpeg.get(pos..pos + 4)?;
        // 0xda starts the picture data: no more headers after it.
        if head[0] != 0xff || head[1] == 0xda {
            return None;
        }
        let len = u16::from_be_bytes([head[2], head[3]]) as usize;
        let body = jpeg.get(pos + 4..pos + 2 + len)?;
        if head[1] == 0xe1 && body.starts_with(EXIF_HEADER) {
            return Some(&body[EXIF_HEADER.len()..]);
        }
        pos += 2 + len;
    }
}

#[derive(Clone, Copy)]
struct Entry {
    kind: u16,
    /// Where the entry's 4-byte value starts.
    value_at: usize,
}

struct Tiff<'a> {
    data: &'a [u8],
    little: bool,
}

impl<'a> Tiff<'a> {
    fn new(data: &'a [u8]) -> Option<Self> {
        let little = match data.get(..2)? {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        Some(Self { data, little })
    }

    fn u16(&self, at: usize) -> Option<u16> {
        let b = self.data.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if self.little { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    }

    fn u32(&self, at: usize) -> Option<u32> {
        let b = self.data.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if self.little { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
    }

    fn first_ifd(&self) -> Option<usize> {
        self.u32(4).map(|v| v as usize)
    }

    /// Where the offset of the following IFD is stored.
    fn next_ifd_at(&self, ifd: usize) -> Option<usize> {
        Some(ifd + 2 + self.u16(ifd)? as usize * 12)
    }

    fn find(&self, ifd: usize, tag: u16) -> Option<Entry> {
        (0..self.u16(ifd)? as usize).find_map(|i| {
            let at = ifd + 2 + i * 12;
            (self.u16(at)? == tag).then_some(Entry { kind: self.u16(at + 2)?, value_at: at + 8 })
        })
    }

    fn value(&self, e: Entry) -> Option<u32> {
        match e.kind {
            TYPE_SHORT => self.u16(e.value_at).map(u32::from),
            TYPE_LONG => self.u32(e.value_at),
            _ => None,
        }
    }
}

/// The EXIF date, from the start of a JPEG.
pub fn date_time(jpeg_start: &[u8]) -> Result<String, String> {
    find_tiff(jpeg_start)
        .and_then(Tiff::new)
        .and_then(|t| {
            let at = t.find(t.first_ifd()?, TAG_DATE_TIME)?.value_at;
            let (len, offset) = (t.u32(at - 4)? as usize, t.u32(at)? as usize);
            let text = t.data.get(offset..offset.checked_add(len)?)?;
            Some(String::from_utf8_lossy(text).into_owned())
        })
        .ok_or_else(|| "No date found in the photo".to_string())
}

fn orientation(jpeg: &[u8]) -> Orientation {
    find_tiff(jpeg)
        .and_then(Tiff::new)
        .and_then(|t| t.value(t.find(t.first_ifd()?, TAG_ORIENTATION)?))
        .and_then(|v| Orientation::from_exif(v as u8))
        .unwrap_or(Orientation::NoTransforms)
}

/// The original EXIF, corrected for a picture that is now upright and `width` x `height`.
/// Everything else (date, camera, lens, position) stays as the camera wrote it.
fn exif_for_export(jpeg: &[u8], width: u32, height: u32) -> Result<Option<Vec<u8>>, String> {
    let Some(data) = find_tiff(jpeg) else { return Ok(None) };
    let mut edits: Vec<(usize, Vec<u8>)> = Vec::new();
    (|| {
        let t = Tiff::new(data)?;
        let long = |v: u32| if t.little { v.to_le_bytes() } else { v.to_be_bytes() }.to_vec();
        let mut set = |e: Entry, v: u32| match e.kind {
            TYPE_SHORT => {
                let v = v as u16;
                let b = if t.little { v.to_le_bytes() } else { v.to_be_bytes() };
                edits.push((e.value_at, b.to_vec()));
            }
            TYPE_LONG => edits.push((e.value_at, long(v))),
            _ => {}
        };
        let ifd0 = t.first_ifd()?;
        if let Some(e) = t.find(ifd0, TAG_ORIENTATION) {
            set(e, 1);
        }
        if let Some(exif) = t.find(ifd0, TAG_EXIF_IFD).and_then(|e| t.value(e)) {
            for (tag, v) in [(TAG_PIXEL_WIDTH, width), (TAG_PIXEL_HEIGHT, height)] {
                if let Some(e) = t.find(exif as usize, tag) {
                    set(e, v);
                }
            }
        }
        // Unlink the camera's thumbnail, which is still in the sensor's orientation.
        let next = t.next_ifd_at(ifd0)?;
        t.u32(next)?;
        edits.push((next, vec![0; 4]));
        Some(())
    })()
    .ok_or("Unreadable EXIF block")?;

    let mut out = data.to_vec();
    for (at, bytes) in edits {
        out[at..at + bytes.len()].copy_from_slice(&bytes);
    }
    Ok(Some(out))
}

/// The small preview the camera embeds, upright. Only needs the start of the file.
pub fn thumbnail(jpeg_start: &[u8]) -> Option<RgbImage> {
    let t = Tiff::new(find_tiff(jpeg_start)?)?;
    let ifd1 = t.u32(t.next_ifd_at(t.first_ifd()?)?)? as usize;
    if ifd1 == 0 {
        return None;
    }
    let offset = t.value(t.find(ifd1, TAG_THUMB_OFFSET)?)? as usize;
    let length = t.value(t.find(ifd1, TAG_THUMB_LENGTH)?)? as usize;
    let bytes = t.data.get(offset..offset.checked_add(length)?)?;
    let mut img = image::load_from_memory_with_format(bytes, ImageFormat::Jpeg).ok()?;
    // Fujifilm pads the 3:2 picture to 4:3 with black bars.
    let (w, h) = (img.width(), img.height());
    if w * 3 == h * 4 {
        let inner = w * 2 / 3;
        img = img.crop_imm(0, (h - inner) / 2, w, inner);
    }
    img.apply_orientation(orientation(jpeg_start));
    Some(img.into_rgb8())
}

/// Decode a JPEG, upright, no larger than `max_edge` on its long side.
pub fn decode(jpeg: &[u8], max_edge: Option<u32>) -> Result<RgbImage, String> {
    let mut rgb = image::load_from_memory_with_format(jpeg, ImageFormat::Jpeg)
        .map_err(|e| e.to_string())?
        .into_rgb8();
    let (w, h) = rgb.dimensions();
    if let Some(max) = max_edge.filter(|m| *m < w.max(h)) {
        let scale = |v: u32| ((v as f64 * max as f64 / w.max(h) as f64).round() as u32).max(1);
        let (nw, nh) = (scale(w), scale(h));
        let src = FirImage::from_vec_u8(w, h, rgb.into_raw(), PixelType::U8x3)
            .map_err(|e| e.to_string())?;
        let mut dst = FirImage::new(nw, nh, PixelType::U8x3);
        Resizer::new()
            .resize(&src, &mut dst, &ResizeOptions::new()) // Lanczos3
            .map_err(|e| e.to_string())?;
        rgb = RgbImage::from_raw(nw, nh, dst.into_vec()).ok_or("Resize failed")?;
    }
    let mut img = DynamicImage::ImageRgb8(rgb);
    img.apply_orientation(orientation(jpeg));
    Ok(img.into_rgb8())
}

/// How each 8-bit level changes when the exposure moves by `ev` stops.
///
/// The gain is applied to linear light, as if the shutter had stayed open longer.
/// When brightening, highlights bend towards white instead of clipping there:
/// a finished JPEG has nothing in reserve above white.
pub fn exposure_curve(ev: f32) -> [u8; 256] {
    /// Higher follows the plain gain for longer, then bends more sharply.
    const KNEE: f32 = 2.5;
    let gain = ev.exp2();
    std::array::from_fn(|level| {
        let v = level as f32 / 255.;
        let linear = if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        let exposed = if gain > 1. {
            let bend = 1. + (gain.powf(KNEE) - 1.) * linear.powf(KNEE);
            gain * linear / bend.powf(1. / KNEE)
        } else {
            gain * linear
        };
        let v = if exposed <= 0.0031308 {
            exposed * 12.92
        } else {
            1.055 * exposed.powf(1. / 2.4) - 0.055
        };
        (v * 255.).round().clamp(0., 255.) as u8
    })
}

/// A smaller, upright copy of a JPEG that keeps its EXIF, `ev` stops brighter.
pub fn shrink(jpeg: &[u8], max_edge: u32, quality: u8, ev: f32) -> Result<Vec<u8>, String> {
    let mut img = decode(jpeg, Some(max_edge))?;
    if ev != 0. {
        let curve = exposure_curve(ev);
        img.iter_mut().for_each(|v| *v = curve[*v as usize]);
    }
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut out, quality);
    if let Some(exif) = exif_for_export(jpeg, img.width(), img.height())? {
        encoder.set_exif_metadata(exif).map_err(|e| e.to_string())?;
    }
    encoder
        .write_image(&img, img.width(), img.height(), ExtendedColorType::Rgb8)
        .map_err(|e| e.to_string())?;
    Ok(out)
}
