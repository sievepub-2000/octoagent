//! Image edits on the pixels (the `image` crate): size, crop, rotate, flip, colour and filters,
//! with typed parameters and ranges — CLI-Anything's filter registry, checked before anything is
//! read. The format of the result follows the output file's extension.

use image::{DynamicImage, ImageFormat, imageops::FilterType};
use serde::{Deserialize, Serialize};

/// Largest side of an image this tool writes, in pixels.
pub const MAX_SIDE: u32 = 20_000;

/// One change of `image.edit`, applied in order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ImageOp {
    /// Scale to `width` and/or `height` in pixels; with one of them the other keeps the aspect
    /// ratio, with both `fit` true keeps it inside that box, false stretches.
    Resize {
        /// New width in pixels.
        #[serde(default)]
        width: Option<u32>,
        /// New height in pixels.
        #[serde(default)]
        height: Option<u32>,
        /// With both sizes: keep the aspect ratio inside that box (default true).
        #[serde(default = "yes")]
        fit: bool,
    },
    /// Scale by a percentage (1-1000).
    Scale {
        /// 50 halves the size, 200 doubles it.
        percent: f32,
    },
    /// Cut out the rectangle at x, y (from the top-left corner) of width × height pixels.
    Crop {
        /// Left edge in pixels.
        x: u32,
        /// Top edge in pixels.
        y: u32,
        /// Width in pixels.
        width: u32,
        /// Height in pixels.
        height: u32,
    },
    /// Turn clockwise by 90, 180 or 270 degrees.
    Rotate {
        /// 90, 180 or 270.
        degrees: i32,
    },
    /// Mirror: "horizontal" (left-right) or "vertical" (top-bottom).
    Flip {
        /// horizontal or vertical.
        direction: FlipDirection,
    },
    /// Shades of grey.
    Grayscale,
    /// Negative colours.
    Invert,
    /// Brighter (positive) or darker (negative), -255..255.
    Brightness {
        /// -255..255.
        value: i32,
    },
    /// More (positive) or less (negative) contrast, -100..100.
    Contrast {
        /// -100..100.
        value: f32,
    },
    /// Gaussian blur, sigma 0.1..50.
    Blur {
        /// Blur radius, 0.1..50.
        sigma: f32,
    },
    /// Unsharp mask: sigma 0.1..50, threshold 0..255 (default 1).
    Sharpen {
        /// Radius, 0.1..50.
        sigma: f32,
        /// Smallest difference that is sharpened, 0..255.
        #[serde(default = "one")]
        threshold: i32,
    },
    /// Rotate the hues by -360..360 degrees.
    HueRotate {
        /// -360..360.
        degrees: i32,
    },
}

fn yes() -> bool {
    true
}
fn one() -> i32 {
    1
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FlipDirection {
    #[serde(alias = "水平", alias = "left_right")]
    Horizontal,
    #[serde(alias = "垂直", alias = "top_bottom")]
    Vertical,
}

fn within<T: PartialOrd + std::fmt::Display>(name: &str, v: T, lo: T, hi: T) -> Result<(), String> {
    if v < lo || v > hi {
        return Err(format!("{name} must be {lo}..{hi}, not {v}"));
    }
    Ok(())
}

impl ImageOp {
    /// Range checks that need no image.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Resize { width, height, .. } => {
                if width.is_none() && height.is_none() {
                    return Err("resize needs width, height or both".into());
                }
                for v in [width, height].into_iter().flatten() {
                    within("width / height", *v, 1, MAX_SIDE)?;
                }
                Ok(())
            }
            Self::Scale { percent } => within("percent", *percent, 1.0, 1000.0),
            Self::Crop { width, height, .. } => {
                if *width == 0 || *height == 0 {
                    return Err("crop width and height must be at least 1".into());
                }
                Ok(())
            }
            Self::Rotate { degrees } => {
                if [90, 180, 270, -90].contains(degrees) {
                    Ok(())
                } else {
                    Err(format!("rotate by 90, 180 or 270 degrees, not {degrees}"))
                }
            }
            Self::Brightness { value } => within("value", *value, -255, 255),
            Self::Contrast { value } => within("value", *value, -100.0, 100.0),
            Self::Blur { sigma } => within("sigma", *sigma, 0.1, 50.0),
            Self::Sharpen { sigma, threshold } => {
                within("sigma", *sigma, 0.1, 50.0)?;
                within("threshold", *threshold, 0, 255)
            }
            Self::HueRotate { degrees } => within("degrees", *degrees, -360, 360),
            Self::Flip { .. } | Self::Grayscale | Self::Invert => Ok(()),
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Resize { .. } => "resize",
            Self::Scale { .. } => "scale",
            Self::Crop { .. } => "crop",
            Self::Rotate { .. } => "rotate",
            Self::Flip { .. } => "flip",
            Self::Grayscale => "grayscale",
            Self::Invert => "invert",
            Self::Brightness { .. } => "brightness",
            Self::Contrast { .. } => "contrast",
            Self::Blur { .. } => "blur",
            Self::Sharpen { .. } => "sharpen",
            Self::HueRotate { .. } => "hue_rotate",
        }
    }
}

fn apply_one(img: DynamicImage, op: &ImageOp) -> Result<DynamicImage, String> {
    let (w, h) = (img.width(), img.height());
    Ok(match op {
        ImageOp::Resize { width, height, fit } => {
            let (nw, nh) = match (width, height) {
                (Some(nw), Some(nh)) => (*nw, *nh),
                (Some(nw), None) => (
                    *nw,
                    ((u64::from(h) * u64::from(*nw)) / u64::from(w).max(1)).max(1) as u32,
                ),
                (None, Some(nh)) => (
                    ((u64::from(w) * u64::from(*nh)) / u64::from(h).max(1)).max(1) as u32,
                    *nh,
                ),
                (None, None) => return Err("resize needs width or height".into()),
            };
            if width.is_some() && height.is_some() && !fit {
                img.resize_exact(nw, nh, FilterType::Lanczos3)
            } else {
                img.resize(nw, nh, FilterType::Lanczos3)
            }
        }
        ImageOp::Scale { percent } => {
            let f = |v: u32| ((v as f32 * percent / 100.0).round() as u32).clamp(1, MAX_SIDE);
            img.resize_exact(f(w), f(h), FilterType::Lanczos3)
        }
        ImageOp::Crop { x, y, width, height } => {
            if u64::from(*x) + u64::from(*width) > u64::from(w)
                || u64::from(*y) + u64::from(*height) > u64::from(h)
            {
                return Err(format!(
                    "the rectangle {width}×{height} at ({x}, {y}) goes outside the image, which is {w}×{h}"
                ));
            }
            img.crop_imm(*x, *y, *width, *height)
        }
        ImageOp::Rotate { degrees } => match degrees.rem_euclid(360) {
            90 => img.rotate90(),
            180 => img.rotate180(),
            _ => img.rotate270(),
        },
        ImageOp::Flip { direction } => match direction {
            FlipDirection::Horizontal => img.fliph(),
            FlipDirection::Vertical => img.flipv(),
        },
        ImageOp::Grayscale => img.grayscale(),
        ImageOp::Invert => {
            let mut img = img;
            img.invert();
            img
        }
        ImageOp::Brightness { value } => img.brighten(*value),
        ImageOp::Contrast { value } => img.adjust_contrast(*value),
        ImageOp::Blur { sigma } => img.blur(*sigma),
        ImageOp::Sharpen { sigma, threshold } => img.unsharpen(*sigma, *threshold),
        ImageOp::HueRotate { degrees } => img.huerotate(*degrees),
    })
}

/// What [`apply`] did, step by step.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Step {
    pub op: &'static str,
    pub width: u32,
    pub height: u32,
}

/// Apply `ops` in order.
pub fn apply(mut img: DynamicImage, ops: &[ImageOp]) -> Result<(DynamicImage, Vec<Step>), String> {
    let mut steps = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        op.validate().map_err(|e| format!("operation {}: {e}", i + 1))?;
        img = apply_one(img, op).map_err(|e| format!("operation {}: {e}", i + 1))?;
        if img.width() > MAX_SIDE || img.height() > MAX_SIDE {
            return Err(format!(
                "operation {}: the image would be larger than {MAX_SIDE} pixels",
                i + 1
            ));
        }
        steps.push(Step {
            op: op.name(),
            width: img.width(),
            height: img.height(),
        });
    }
    Ok((img, steps))
}

/// The format for an output extension.
pub fn format_for(ext: &str) -> Result<ImageFormat, String> {
    Ok(match ext {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "gif" => ImageFormat::Gif,
        "bmp" => ImageFormat::Bmp,
        "webp" => ImageFormat::WebP,
        other => {
            return Err(format!(
                "cannot write .{other} images; use png, jpg, gif, bmp or webp"
            ));
        }
    })
}

/// Encode `img` as `format` (JPEG has no alpha channel, so it is dropped first).
pub fn encode(img: &DynamicImage, format: ImageFormat) -> Result<Vec<u8>, String> {
    let img = match format {
        ImageFormat::Jpeg => DynamicImage::ImageRgb8(img.to_rgb8()),
        ImageFormat::Bmp | ImageFormat::WebP if !img.color().has_alpha() => {
            DynamicImage::ImageRgb8(img.to_rgb8())
        }
        ImageFormat::WebP => DynamicImage::ImageRgba8(img.to_rgba8()),
        _ => img.clone(),
    };
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, format)
        .map_err(|e| format!("encoding the image: {e}"))?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checker(w: u32, h: u32) -> DynamicImage {
        DynamicImage::ImageRgb8(image::RgbImage::from_fn(w, h, |x, y| {
            if (x + y) % 2 == 0 {
                image::Rgb([255, 0, 0])
            } else {
                image::Rgb([0, 0, 255])
            }
        }))
    }

    #[test]
    fn operations_change_the_size_as_asked() {
        let (img, steps) = apply(
            checker(400, 200),
            &[
                ImageOp::Resize {
                    width: Some(200),
                    height: None,
                    fit: true,
                },
                ImageOp::Rotate { degrees: 90 },
                ImageOp::Crop {
                    x: 10,
                    y: 10,
                    width: 50,
                    height: 80,
                },
                ImageOp::Scale { percent: 50.0 },
                ImageOp::Grayscale,
                ImageOp::Sharpen {
                    sigma: 1.0,
                    threshold: 1,
                },
            ],
        )
        .expect("apply");
        assert_eq!((steps[0].width, steps[0].height), (200, 100));
        assert_eq!((steps[1].width, steps[1].height), (100, 200));
        assert_eq!((img.width(), img.height()), (25, 40));
        let flipped = apply(
            checker(3, 1),
            &[ImageOp::Flip {
                direction: FlipDirection::Horizontal,
            }],
        )
        .expect("flip")
        .0;
        assert_eq!(
            flipped.to_rgb8().get_pixel(0, 0).0,
            [255, 0, 0],
            "3 wide: the ends match"
        );
    }

    #[test]
    fn bad_parameters_are_refused_with_the_range() {
        let e = apply(
            checker(10, 10),
            &[ImageOp::Crop {
                x: 5,
                y: 5,
                width: 10,
                height: 2,
            }],
        )
        .expect_err("crop");
        assert!(e.contains("10×10"), "{e}");
        assert!(
            ImageOp::Brightness { value: 300 }
                .validate()
                .expect_err("b")
                .contains("-255..255")
        );
        assert!(ImageOp::Rotate { degrees: 45 }.validate().is_err());
        assert!(
            ImageOp::Resize {
                width: None,
                height: None,
                fit: true
            }
            .validate()
            .is_err()
        );
        let json: ImageOp = serde_json::from_str(r#"{"op":"flip","direction":"水平"}"#).expect("alias");
        assert_eq!(
            json,
            ImageOp::Flip {
                direction: FlipDirection::Horizontal
            }
        );
    }

    #[test]
    fn every_output_format_decodes_again() {
        let img = checker(8, 6);
        for ext in ["png", "jpg", "gif", "bmp", "webp"] {
            let bytes = encode(&img, format_for(ext).expect("fmt")).expect(ext);
            let back = image::load_from_memory(&bytes).expect(ext);
            assert_eq!((back.width(), back.height()), (8, 6), "{ext}");
        }
        assert!(format_for("tiff").is_err());
    }
}
