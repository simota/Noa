use noa_gpui_scene::{Point, Rect};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PageMap {
    page: Rect,
    css_width: f64,
    css_height: f64,
}

impl PageMap {
    pub fn fit(area: Rect, css_width: f64, css_height: f64) -> Option<PageMap> {
        let measurable = |side: f64| side.is_finite() && side > 0.0;
        if area.is_empty() || !measurable(css_width) || !measurable(css_height) {
            return None;
        }
        let scale = (f64::from(area.width) / css_width)
            .min(f64::from(area.height) / css_height)
            .min(1.0);
        let (width, height) = ((css_width * scale) as f32, (css_height * scale) as f32);
        let page = Rect::new(
            area.x + centring_offset(area.width, width),
            area.y + centring_offset(area.height, height),
            width,
            height,
        );
        (!page.is_empty()).then_some(PageMap {
            page,
            css_width,
            css_height,
        })
    }

    pub fn rect(&self) -> Rect {
        self.page
    }

    pub fn to_css(&self, pos: Point) -> Option<(f64, f64)> {
        let inside = (self.page.x..=self.page.right()).contains(&pos.x)
            && (self.page.y..=self.page.bottom()).contains(&pos.y);
        inside.then(|| self.to_css_clamped(pos))
    }

    pub fn to_css_clamped(&self, pos: Point) -> (f64, f64) {
        let along = |at: f32, start: f32, length: f32, css: f64| {
            (f64::from(at - start) / f64::from(length)).clamp(0.0, 1.0) * css
        };
        (
            along(pos.x, self.page.x, self.page.width, self.css_width),
            along(pos.y, self.page.y, self.page.height, self.css_height),
        )
    }

    pub fn css_per_point(&self) -> f64 {
        self.css_width / f64::from(self.page.width)
    }
}

fn centring_offset(available: f32, used: f32) -> f32 {
    ((available - used) / 2.0).max(0.0).floor()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEVICES: [(f64, f64); 3] = [(390.0, 844.0), (820.0, 1180.0), (1280.0, 800.0)];
    const PAGE_SCALES: [f64; 2] = [1.0, 0.325];
    const LARGER: Rect = Rect::new(12.0, 96.0, 5000.0, 4200.0);
    const NARROWER: Rect = Rect::new(7.5, 60.0, 300.0, 4200.0);
    const FLATTER: Rect = Rect::new(0.0, 33.0, 5000.0, 120.0);

    fn pages() -> impl Iterator<Item = (f64, f64)> {
        DEVICES.into_iter().flat_map(|(width, height)| {
            PAGE_SCALES.map(|page_scale| (width / page_scale, height / page_scale))
        })
    }

    fn close((x, y): (f64, f64), (css_x, css_y): (f64, f64)) {
        let near = |a: f64, b: f64| (a - b).abs() <= 0.02 + b.abs() * 1e-4;
        assert!(
            near(x, css_x) && near(y, css_y),
            "({x}, {y}) is not ({css_x}, {css_y})"
        );
    }

    fn corners_and_centre_agree(area: Rect) {
        for (css_width, css_height) in pages() {
            let map = PageMap::fit(area, css_width, css_height).unwrap();
            let page = map.rect();
            for (across, down) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0), (0.5, 0.5)] {
                let at = |start: f32, end: f32, part: f32| {
                    if part == 1.0 {
                        end
                    } else {
                        start + (end - start) * part
                    }
                };
                let pos = Point::new(
                    at(page.x, page.right(), across),
                    at(page.y, page.bottom(), down),
                );
                let css = (css_width * f64::from(across), css_height * f64::from(down));
                close(map.to_css(pos).unwrap(), css);
                close(map.to_css_clamped(pos), css);
            }
        }
    }

    #[test]
    fn corners_and_centre_map_to_css_in_an_area_larger_than_the_page() {
        corners_and_centre_agree(LARGER);
    }

    #[test]
    fn corners_and_centre_map_to_css_in_an_area_narrower_than_the_page() {
        corners_and_centre_agree(NARROWER);
    }

    #[test]
    fn corners_and_centre_map_to_css_in_an_area_flatter_than_the_page() {
        corners_and_centre_agree(FLATTER);
    }

    #[test]
    fn a_page_is_never_enlarged() {
        for (css_width, css_height) in pages() {
            let page = PageMap::fit(LARGER, css_width, css_height).unwrap().rect();
            close(
                (f64::from(page.width), f64::from(page.height)),
                (css_width, css_height),
            );
        }
    }

    #[test]
    fn a_page_stays_inside_its_area_and_keeps_its_shape() {
        for area in [LARGER, NARROWER, FLATTER] {
            for (css_width, css_height) in pages() {
                let page = PageMap::fit(area, css_width, css_height).unwrap().rect();
                assert!(page.x >= area.x && page.y >= area.y, "{page:?}");
                assert!(page.right() <= area.right() + 0.01, "{page:?}");
                assert!(page.bottom() <= area.bottom() + 0.01, "{page:?}");
                let shape = f64::from(page.width) / f64::from(page.height);
                assert!((shape - css_width / css_height).abs() < 1e-3, "{page:?}");
            }
        }
    }

    #[test]
    fn a_page_is_centred_in_what_it_leaves_free() {
        let page = PageMap::fit(Rect::new(10.0, 20.0, 590.0, 1000.0), 390.0, 844.0)
            .unwrap()
            .rect();
        assert_eq!(page, Rect::new(110.0, 98.0, 390.0, 844.0));
    }

    #[test]
    fn a_position_outside_the_page_has_no_css_point() {
        let map = PageMap::fit(Rect::new(0.0, 0.0, 600.0, 900.0), 390.0, 844.0).unwrap();
        let page = map.rect();
        for pos in [
            Point::new(page.x - 0.5, page.y + 5.0),
            Point::new(page.right() + 0.5, page.y + 5.0),
            Point::new(page.x + 5.0, page.y - 0.5),
            Point::new(page.x + 5.0, page.bottom() + 0.5),
        ] {
            assert_eq!(map.to_css(pos), None, "{pos:?}");
        }
    }

    #[test]
    fn a_clamped_position_stays_on_the_page() {
        let map = PageMap::fit(Rect::new(50.0, 50.0, 195.0, 422.0), 390.0, 844.0).unwrap();
        for (pos, css) in [
            (Point::new(0.0, 0.0), (0.0, 0.0)),
            (Point::new(900.0, 261.0), (390.0, 422.0)),
            (Point::new(147.5, 9000.0), (195.0, 844.0)),
        ] {
            assert_eq!(map.to_css_clamped(pos), css);
        }
    }

    #[test]
    fn a_point_of_the_window_covers_more_css_on_a_scaled_page() {
        let area = Rect::new(0.0, 0.0, 390.0, 844.0);
        let plain = PageMap::fit(area, 390.0, 844.0).unwrap();
        assert_eq!(plain.css_per_point(), 1.0);
        let wide = PageMap::fit(area, 1200.0, 844.0 / 0.325).unwrap();
        assert!((wide.css_per_point() - 1.0 / 0.325).abs() < 1e-3);
    }

    #[test]
    fn nothing_is_mapped_without_room_or_without_a_page() {
        let area = Rect::new(0.0, 0.0, 100.0, 100.0);
        assert_eq!(
            PageMap::fit(Rect::new(0.0, 0.0, 0.0, 50.0), 390.0, 844.0),
            None
        );
        for (width, height) in [(0.0, 844.0), (390.0, -1.0), (f64::NAN, 844.0)] {
            assert_eq!(PageMap::fit(area, width, height), None);
        }
        assert_eq!(PageMap::fit(area, f64::INFINITY, 844.0), None);
    }
}
