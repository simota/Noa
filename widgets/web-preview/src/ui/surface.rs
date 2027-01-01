use noa_gpui_scene::{Point, Rect};
use web_preview::error::{Error, ErrorCode, Result};
use web_preview::frame::Rgba;

pub(crate) const CAN_SHOW_PAGES: bool = native::CAN_SHOW_PAGES;

pub(super) fn name_the_window(title: &str) {
    native::name_the_window(title);
}

pub(crate) struct Surface {
    placed: Option<Rect>,
    native: native::Layer,
    #[cfg(test)]
    sessions_ended: std::cell::Cell<usize>,
}

impl Surface {
    pub fn new() -> Self {
        Self {
            placed: None,
            native: native::Layer::default(),
            #[cfg(test)]
            sessions_ended: Default::default(),
        }
    }

    pub fn show(&mut self, image: &Rgba) -> Result<()> {
        self.native
            .show(image, self.placed)
            .map_err(|reason| Error::new(ErrorCode::Unavailable, reason))
    }

    pub fn place(&mut self, rect: Option<Rect>) {
        if self.placed != rect {
            self.placed = rect;
            self.native.place(rect);
        }
    }

    pub fn pointer_in_the_window(&self) -> Option<Point> {
        self.native.pointer_in_the_window()
    }

    pub fn end_the_session_of_the_input_method(&self) {
        #[cfg(test)]
        self.sessions_ended.set(self.sessions_ended.get() + 1);
        self.native.end_the_session_of_the_input_method();
    }

    #[cfg(test)]
    pub fn sessions_ended(&self) -> usize {
        self.sessions_ended.get()
    }

    #[cfg(test)]
    pub fn placed(&self) -> Option<Rect> {
        self.placed
    }
}

#[cfg(target_os = "macos")]
mod native {
    use std::ptr;

    use noa_gpui_scene::{Point, Rect};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObjectProtocol};
    use objc2::{MainThreadMarker, msg_send, sel};
    use objc2_app_kit::{NSApplication, NSWindow};
    use objc2_core_foundation::{CFData, CFRetained, CGPoint, CGRect, CGSize};
    use objc2_core_graphics::{
        CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage,
        CGImageAlphaInfo, kCGColorSpaceSRGB,
    };
    use objc2_foundation::NSString;
    use objc2_quartz_core::{CALayer, CATransaction};
    use web_preview::frame::Rgba;

    pub const CAN_SHOW_PAGES: bool = true;
    const ABOVE_THE_WINDOW_CONTENT: f64 = 1.0;
    const BITS_PER_CHANNEL: usize = 8;
    const BYTES_PER_PIXEL: usize = 4;

    #[derive(Default)]
    pub struct Layer {
        layer: Option<Retained<CALayer>>,
        window: Option<Retained<NSWindow>>,
    }

    impl Layer {
        pub fn show(&mut self, image: &Rgba, placed: Option<Rect>) -> Result<(), &'static str> {
            let main = MainThreadMarker::new()
                .ok_or("ページの表示はメインスレッドからだけ更新できます")?;
            let picture = picture_of(image).ok_or("ページの画像を作成できません")?;
            let layer = match &self.layer {
                Some(layer) => layer,
                None => {
                    let (layer, window) = layer_in_the_window(main)
                        .ok_or("ページを表示するウィンドウがありません")?;
                    arrange(&layer, placed);
                    self.window = Some(window);
                    self.layer.insert(layer)
                }
            };
            let contents: &AnyObject = picture.as_ref();
            at_once(|| {
                // SAFETY: a CGImage is one of the types `CALayer.contents` takes.
                unsafe { layer.setContents(Some(contents)) }
            });
            Ok(())
        }

        pub fn pointer_in_the_window(&self) -> Option<Point> {
            let window = self.window.as_ref()?;
            let at = window.mouseLocationOutsideOfEventStream();
            let at = window.contentView()?.convertPoint_fromView(at, None);
            Some(Point::new(at.x as f32, at.y as f32))
        }

        pub fn end_the_session_of_the_input_method(&self) {
            let window = MainThreadMarker::new()
                .and_then(|main| NSApplication::sharedApplication(main).keyWindow());
            let view = window.and_then(|window| window.firstResponder());
            let Some(view) = view.filter(|view| view.respondsToSelector(sel!(unmarkText))) else {
                return;
            };
            // SAFETY: NSTextInputClient declares `unmarkText` without arguments or a result.
            unsafe {
                let () = msg_send![&*view, unmarkText];
            }
        }

        pub fn place(&self, rect: Option<Rect>) {
            if let (Some(layer), Some(_)) = (&self.layer, MainThreadMarker::new()) {
                arrange(layer, rect);
            }
        }
    }

    pub fn name_the_window(title: &str) {
        let window = MainThreadMarker::new().and_then(own_window);
        if let Some((_, window)) = window {
            window.setTitle(&NSString::from_str(title));
        }
    }

    fn own_window(main: MainThreadMarker) -> Option<(Retained<CALayer>, Retained<NSWindow>)> {
        NSApplication::sharedApplication(main)
            .windows()
            .iter()
            .find_map(|window| Some((window.contentView()?.layer()?, window)))
    }

    fn at_once(change: impl FnOnce()) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        change();
        CATransaction::commit();
    }

    fn arrange(layer: &CALayer, rect: Option<Rect>) {
        at_once(|| {
            layer.setHidden(rect.is_none());
            if let Some(rect) = rect {
                layer.setFrame(CGRect::new(
                    CGPoint::new(rect.x.into(), rect.y.into()),
                    CGSize::new(rect.width.into(), rect.height.into()),
                ));
            }
        });
    }

    fn layer_in_the_window(
        main: MainThreadMarker,
    ) -> Option<(Retained<CALayer>, Retained<NSWindow>)> {
        let (below, window) = own_window(main)?;
        let layer = CALayer::new();
        layer.setZPosition(ABOVE_THE_WINDOW_CONTENT);
        below.addSublayer(&layer);
        Some((layer, window))
    }

    fn picture_of(image: &Rgba) -> Option<CFRetained<CGImage>> {
        let (width, height) = (image.width as usize, image.height as usize);
        let bytes_per_row = width * BYTES_PER_PIXEL;
        if image.pixels.len() != bytes_per_row * height {
            return None;
        }
        // SAFETY: the name is a constant that CoreGraphics exports.
        let colors = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
        let pixels = CGDataProvider::with_cf_data(Some(&CFData::from_bytes(&image.pixels)))?;
        // SAFETY: a null decode array asks for the default one.
        unsafe {
            CGImage::new(
                width,
                height,
                BITS_PER_CHANNEL,
                BITS_PER_CHANNEL * BYTES_PER_PIXEL,
                bytes_per_row,
                Some(&colors),
                CGBitmapInfo(CGImageAlphaInfo::Last.0),
                Some(&pixels),
                ptr::null(),
                true,
                CGColorRenderingIntent::RenderingIntentDefault,
            )
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_picture_keeps_its_size_and_needs_all_its_pixels() {
            let mut image = Rgba {
                width: 3,
                height: 2,
                pixels: vec![255; 24],
            };
            let picture = picture_of(&image).unwrap();
            assert_eq!(CGImage::width(Some(&picture)), 3);
            assert_eq!(CGImage::height(Some(&picture)), 2);
            image.pixels.pop();
            assert!(picture_of(&image).is_none());
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod native {
    use noa_gpui_scene::{Point, Rect};
    use web_preview::frame::Rgba;

    pub const CAN_SHOW_PAGES: bool = false;

    pub fn name_the_window(_title: &str) {}

    #[derive(Default)]
    pub struct Layer;

    impl Layer {
        pub fn pointer_in_the_window(&self) -> Option<Point> {
            None
        }

        pub fn show(&mut self, _image: &Rgba, _placed: Option<Rect>) -> Result<(), &'static str> {
            Err("ページの表示は macOS だけで利用できます")
        }

        pub fn place(&self, _rect: Option<Rect>) {}

        pub fn end_the_session_of_the_input_method(&self) {}
    }
}
