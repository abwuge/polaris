use serde::{Deserialize, Serialize};

use crate::config::CoordinateSpace;

pub const NORMALIZED_MAX: f64 = 1000.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub id: u32,
    pub name: String,
    pub is_main: bool,
    pub origin_x: f64,
    pub origin_y: f64,
    pub logical_width: f64,
    pub logical_height: f64,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub backing_scale_factor: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LogicalPoint {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NormalizedPoint {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LogicalRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NormalizedRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

fn sanitize_finite(value: f64, fallback: f64) -> f64 {
    if value.is_finite() {
        value
    } else {
        fallback
    }
}

impl NormalizedPoint {
    pub fn clamped(self) -> Self {
        Self {
            x: sanitize_finite(self.x, 0.0).clamp(0.0, NORMALIZED_MAX),
            y: sanitize_finite(self.y, 0.0).clamp(0.0, NORMALIZED_MAX),
        }
    }
}

impl LogicalRect {
    pub fn center(self) -> LogicalPoint {
        LogicalPoint {
            x: self.x + self.width.max(0.0) * 0.5,
            y: self.y + self.height.max(0.0) * 0.5,
        }
    }

    pub fn contains_point(self, point: LogicalPoint) -> bool {
        self.width > 0.0
            && self.height > 0.0
            && point.x >= self.x
            && point.x <= self.x + self.width
            && point.y >= self.y
            && point.y <= self.y + self.height
    }
}

impl NormalizedRect {
    pub fn clamped(self) -> Self {
        let x0 = sanitize_finite(self.x, 0.0).clamp(0.0, NORMALIZED_MAX);
        let y0 = sanitize_finite(self.y, 0.0).clamp(0.0, NORMALIZED_MAX);
        let x1 = sanitize_finite(self.x + self.width.max(0.0), x0).clamp(x0, NORMALIZED_MAX);
        let y1 = sanitize_finite(self.y + self.height.max(0.0), y0).clamp(y0, NORMALIZED_MAX);
        Self {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        }
    }
}

impl DisplayInfo {
    pub fn bounds(&self) -> LogicalRect {
        LogicalRect {
            x: self.origin_x,
            y: self.origin_y,
            width: self.logical_width.max(0.0),
            height: self.logical_height.max(0.0),
        }
    }

    pub fn contains_logical_point(&self, point: LogicalPoint) -> bool {
        let w = self.logical_width.max(0.0);
        let h = self.logical_height.max(0.0);
        point.x >= self.origin_x
            && point.x <= self.origin_x + w
            && point.y >= self.origin_y
            && point.y <= self.origin_y + h
    }

    pub fn clamp_logical_point(&self, point: LogicalPoint) -> LogicalPoint {
        let min_x = self.origin_x;
        let max_x = self.origin_x + self.logical_width.max(0.0);
        let min_y = self.origin_y;
        let max_y = self.origin_y + self.logical_height.max(0.0);
        LogicalPoint {
            x: sanitize_finite(point.x, min_x).clamp(min_x, max_x),
            y: sanitize_finite(point.y, min_y).clamp(min_y, max_y),
        }
    }

    pub fn clamp_logical_rect(&self, rect: LogicalRect) -> LogicalRect {
        let min_x = self.origin_x;
        let max_x = self.origin_x + self.logical_width.max(0.0);
        let min_y = self.origin_y;
        let max_y = self.origin_y + self.logical_height.max(0.0);

        let x0 = sanitize_finite(rect.x, min_x).clamp(min_x, max_x);
        let y0 = sanitize_finite(rect.y, min_y).clamp(min_y, max_y);
        let x1 = sanitize_finite(rect.x + rect.width.max(0.0), x0).clamp(x0, max_x);
        let y1 = sanitize_finite(rect.y + rect.height.max(0.0), y0).clamp(y0, max_y);
        LogicalRect {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        }
    }

    /// Converts normalized `[0.0..=1000.0]` coordinates into display-offset logical points.
    pub fn normalized_to_logical(&self, point: NormalizedPoint) -> LogicalPoint {
        let p = point.clamped();
        let w = self.logical_width.max(0.0);
        let h = self.logical_height.max(0.0);
        LogicalPoint {
            x: self.origin_x + (p.x / NORMALIZED_MAX) * w,
            y: self.origin_y + (p.y / NORMALIZED_MAX) * h,
        }
    }

    /// Converts global logical coordinates into display-relative normalized `[0.0..=1000.0]`.
    pub fn logical_to_normalized(&self, point: LogicalPoint) -> NormalizedPoint {
        let clamped = self.clamp_logical_point(point);
        let nx = if self.logical_width > 0.0 {
            ((clamped.x - self.origin_x) / self.logical_width) * NORMALIZED_MAX
        } else {
            0.0
        };
        let ny = if self.logical_height > 0.0 {
            ((clamped.y - self.origin_y) / self.logical_height) * NORMALIZED_MAX
        } else {
            0.0
        };
        NormalizedPoint { x: nx, y: ny }.clamped()
    }

    pub fn normalized_rect_to_logical(&self, rect: NormalizedRect) -> LogicalRect {
        let r = rect.clamped();
        let top_left = self.normalized_to_logical(NormalizedPoint { x: r.x, y: r.y });
        let bottom_right = self.normalized_to_logical(NormalizedPoint {
            x: r.x + r.width,
            y: r.y + r.height,
        });
        LogicalRect {
            x: top_left.x,
            y: top_left.y,
            width: (bottom_right.x - top_left.x).max(0.0),
            height: (bottom_right.y - top_left.y).max(0.0),
        }
    }

    pub fn logical_rect_to_normalized(&self, rect: LogicalRect) -> NormalizedRect {
        let r = self.clamp_logical_rect(rect);
        let top_left = self.logical_to_normalized(LogicalPoint { x: r.x, y: r.y });
        let bottom_right = self.logical_to_normalized(LogicalPoint {
            x: r.x + r.width,
            y: r.y + r.height,
        });
        NormalizedRect {
            x: top_left.x,
            y: top_left.y,
            width: (bottom_right.x - top_left.x).max(0.0),
            height: (bottom_right.y - top_left.y).max(0.0),
        }
        .clamped()
    }

    /// Converts a logical point on this display to a pixel coordinate in a scaled screenshot
    /// of dimensions `(image_width, image_height)`.
    pub fn logical_to_image_pixel(
        &self,
        point: LogicalPoint,
        image_width: u32,
        image_height: u32,
    ) -> (u32, u32) {
        let norm = self.logical_to_normalized(point);
        self.normalized_to_image_pixel(norm, image_width, image_height)
    }

    /// Converts a pixel coordinate inside a scaled screenshot `(image_width, image_height)`
    /// back into global logical coordinates on this display.
    pub fn image_pixel_to_logical(
        &self,
        px: u32,
        py: u32,
        image_width: u32,
        image_height: u32,
    ) -> LogicalPoint {
        let norm = self.image_pixel_to_normalized(px, py, image_width, image_height);
        self.normalized_to_logical(norm)
    }

    /// Converts normalized `[0..1000]` coordinates to pixel coordinates in a scaled screenshot.
    pub fn normalized_to_image_pixel(
        &self,
        point: NormalizedPoint,
        image_width: u32,
        image_height: u32,
    ) -> (u32, u32) {
        let p = point.clamped();
        let max_px = image_width.saturating_sub(1);
        let max_py = image_height.saturating_sub(1);
        let px = if image_width == 0 {
            0
        } else {
            ((p.x / NORMALIZED_MAX) * f64::from(image_width))
                .round()
                .clamp(0.0, f64::from(max_px)) as u32
        };
        let py = if image_height == 0 {
            0
        } else {
            ((p.y / NORMALIZED_MAX) * f64::from(image_height))
                .round()
                .clamp(0.0, f64::from(max_py)) as u32
        };
        (px, py)
    }

    /// Converts pixel coordinates in a scaled screenshot into normalized `[0..1000]`.
    pub fn image_pixel_to_normalized(
        &self,
        px: u32,
        py: u32,
        image_width: u32,
        image_height: u32,
    ) -> NormalizedPoint {
        let nx = if image_width == 0 {
            0.0
        } else {
            (f64::from(px.min(image_width)) / f64::from(image_width)) * NORMALIZED_MAX
        };
        let ny = if image_height == 0 {
            0.0
        } else {
            (f64::from(py.min(image_height)) / f64::from(image_height)) * NORMALIZED_MAX
        };
        NormalizedPoint { x: nx, y: ny }.clamped()
    }

    /// Converts a logical point on this display to native backing-store pixels (accounting for Retina scale).
    pub fn logical_to_backing_pixel(&self, point: LogicalPoint) -> (u32, u32) {
        let clamped = self.clamp_logical_point(point);
        let scale = self.effective_scale_factor();
        let rel_x = (clamped.x - self.origin_x) * scale;
        let rel_y = (clamped.y - self.origin_y) * scale;
        let max_x = self.pixel_width.saturating_sub(1);
        let max_y = self.pixel_height.saturating_sub(1);
        let px = rel_x.round().clamp(0.0, f64::from(max_x)) as u32;
        let py = rel_y.round().clamp(0.0, f64::from(max_y)) as u32;
        (px, py)
    }

    /// Converts native backing-store pixel coordinates (e.g., 2x/3x Retina) back into logical points.
    pub fn backing_pixel_to_logical(&self, px: u32, py: u32) -> LogicalPoint {
        let scale = self.effective_scale_factor();
        let clamped_px = px.min(self.pixel_width);
        let clamped_py = py.min(self.pixel_height);
        self.clamp_logical_point(LogicalPoint {
            x: self.origin_x + f64::from(clamped_px) / scale,
            y: self.origin_y + f64::from(clamped_py) / scale,
        })
    }

    pub fn effective_scale_factor(&self) -> f64 {
        if self.backing_scale_factor.is_finite() && self.backing_scale_factor > 0.0 {
            self.backing_scale_factor
        } else if self.logical_width > 0.0 && self.pixel_width > 0 {
            f64::from(self.pixel_width) / self.logical_width
        } else {
            1.0
        }
    }
}

/// Resolves an input `(x, y)` in either `Normalized` or `Logical` space to a clamped logical point.
pub fn resolve_point(
    display: &DisplayInfo,
    x: f64,
    y: f64,
    space: CoordinateSpace,
) -> LogicalPoint {
    match space {
        CoordinateSpace::Normalized => display.normalized_to_logical(NormalizedPoint { x, y }),
        CoordinateSpace::Logical => display.clamp_logical_point(LogicalPoint { x, y }),
    }
}

/// Resolves a region rectangle in either `Normalized` or `Logical` space into a clamped logical rectangle.
pub fn resolve_rect(
    display: &DisplayInfo,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    space: CoordinateSpace,
) -> LogicalRect {
    match space {
        CoordinateSpace::Normalized => display.normalized_rect_to_logical(NormalizedRect {
            x,
            y,
            width,
            height,
        }),
        CoordinateSpace::Logical => display.clamp_logical_rect(LogicalRect {
            x,
            y,
            width,
            height,
        }),
    }
}

/// Picks the display matching `display_id`, or the main display, or the first display.
pub fn select_display(displays: &[DisplayInfo], display_id: Option<u32>) -> Option<&DisplayInfo> {
    if let Some(id) = display_id {
        if let Some(found) = displays.iter().find(|d| d.id == id) {
            return Some(found);
        }
    }
    displays
        .iter()
        .find(|d| d.is_main)
        .or_else(|| displays.first())
}

/// Finds the display containing `point`, falling back to the main/first display.
#[cfg(any(target_os = "macos", test))]
pub fn display_for_point(displays: &[DisplayInfo], point: LogicalPoint) -> Option<&DisplayInfo> {
    displays
        .iter()
        .find(|d| d.contains_logical_point(point))
        .or_else(|| select_display(displays, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn retina_main_display() -> DisplayInfo {
        DisplayInfo {
            id: 1,
            name: "Display 1 (Main)".into(),
            is_main: true,
            origin_x: 0.0,
            origin_y: 0.0,
            logical_width: 1512.0,
            logical_height: 982.0,
            pixel_width: 3024,
            pixel_height: 1964,
            backing_scale_factor: 2.0,
        }
    }

    fn left_3x_secondary_display() -> DisplayInfo {
        DisplayInfo {
            id: 2,
            name: "Display 2".into(),
            is_main: false,
            origin_x: -1280.0,
            origin_y: 120.0,
            logical_width: 1280.0,
            logical_height: 720.0,
            pixel_width: 3840,
            pixel_height: 2160,
            backing_scale_factor: 3.0,
        }
    }

    #[test]
    fn normalized_logical_roundtrip_on_main_retina_display() {
        let d = retina_main_display();
        let logical = d.normalized_to_logical(NormalizedPoint { x: 500.0, y: 250.0 });
        assert!((logical.x - 756.0).abs() < 1e-6);
        assert!((logical.y - 245.5).abs() < 1e-6);

        let back = d.logical_to_normalized(logical);
        assert!((back.x - 500.0).abs() < 1e-6);
        assert!((back.y - 250.0).abs() < 1e-6);
    }

    #[test]
    fn multi_display_negative_offset_roundtrip_and_clamping() {
        let d = left_3x_secondary_display();
        // Center of secondary screen with negative origin_x and positive origin_y
        let logical = d.normalized_to_logical(NormalizedPoint { x: 500.0, y: 500.0 });
        assert!((logical.x - (-640.0)).abs() < 1e-6);
        assert!((logical.y - 480.0).abs() < 1e-6);

        let back = d.logical_to_normalized(logical);
        assert!((back.x - 500.0).abs() < 1e-6);
        assert!((back.y - 500.0).abs() < 1e-6);

        // Out-of-bounds clamping in both spaces
        let clamped_norm = d.normalized_to_logical(NormalizedPoint { x: -50.0, y: 1500.0 });
        assert!((clamped_norm.x - (-1280.0)).abs() < 1e-6);
        assert!((clamped_norm.y - 840.0).abs() < 1e-6);

        let clamped_back = d.logical_to_normalized(LogicalPoint {
            x: -5000.0,
            y: 9999.0,
        });
        assert!((clamped_back.x - 0.0).abs() < 1e-6);
        assert!((clamped_back.y - 1000.0).abs() < 1e-6);
    }

    #[test]
    fn scaled_screenshot_pixel_roundtrip_with_retina_downscale() {
        let d = retina_main_display();
        // Original Retina screenshot is 3024x1964, downscaled to width 1280 -> height 831
        let (img_w, img_h) = (1280, 831);
        let logical = LogicalPoint { x: 756.0, y: 491.0 }; // exact center
        let (px, py) = d.logical_to_image_pixel(logical, img_w, img_h);
        assert_eq!(px, 640);
        assert_eq!(py, 416);

        let back = d.image_pixel_to_logical(px, py, img_w, img_h);
        assert!((back.x - 756.0).abs() < 2.0);
        assert!((back.y - 491.0).abs() < 2.0);

        let norm = d.image_pixel_to_normalized(px, py, img_w, img_h);
        assert!((norm.x - 500.0).abs() < 1.0);
        assert!((norm.y - 500.0).abs() < 2.0);
    }

    #[test]
    fn backing_pixel_conversions_support_2x_and_3x_retina() {
        let d2 = retina_main_display();
        let (px2, py2) = d2.logical_to_backing_pixel(LogicalPoint { x: 100.0, y: 200.0 });
        assert_eq!((px2, py2), (200, 400));
        let back2 = d2.backing_pixel_to_logical(px2, py2);
        assert!((back2.x - 100.0).abs() < 1e-6);
        assert!((back2.y - 200.0).abs() < 1e-6);

        let d3 = left_3x_secondary_display();
        // 100 logical points inside secondary display => (-1180, 220)
        let (px3, py3) = d3.logical_to_backing_pixel(LogicalPoint { x: -1180.0, y: 220.0 });
        assert_eq!((px3, py3), (300, 300));
        let back3 = d3.backing_pixel_to_logical(px3, py3);
        assert!((back3.x - (-1180.0)).abs() < 1e-6);
        assert!((back3.y - 220.0).abs() < 1e-6);
    }

    #[test]
    fn rect_conversion_and_display_selection() {
        let displays = vec![retina_main_display(), left_3x_secondary_display()];
        let secondary = select_display(&displays, Some(2)).unwrap();
        assert_eq!(secondary.id, 2);

        let rect = resolve_rect(
            secondary,
            250.0,
            500.0,
            500.0,
            500.0,
            CoordinateSpace::Normalized,
        );
        assert!((rect.x - (-960.0)).abs() < 1e-6);
        assert!((rect.y - 480.0).abs() < 1e-6);
        assert!((rect.width - 640.0).abs() < 1e-6);
        assert!((rect.height - 360.0).abs() < 1e-6);

        let norm_back = secondary.logical_rect_to_normalized(rect);
        assert!((norm_back.x - 250.0).abs() < 1e-6);
        assert!((norm_back.y - 500.0).abs() < 1e-6);
        assert!((norm_back.width - 500.0).abs() < 1e-6);
        assert!((norm_back.height - 500.0).abs() < 1e-6);

        let found = display_for_point(&displays, LogicalPoint { x: -500.0, y: 300.0 }).unwrap();
        assert_eq!(found.id, 2);
    }
}
