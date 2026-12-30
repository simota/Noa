use std::cell::Cell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;
use std::ptr::{NonNull, null, null_mut};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use objc2::rc::{Allocated, Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, NSObject};
use objc2::{define_class, msg_send};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::NSString;

use super::phone::{Button, Element, Key, Phone, Touch, check_upright, on_screen};
use super::{simctl, unavailable};
use crate::error::{Error, ErrorCode, Result};
use crate::frame::Rgba;
use crate::model::CssRect;

const CORE_SIMULATOR: &str =
    "/Library/Developer/PrivateFrameworks/CoreSimulator.framework/CoreSimulator";
const TRANSLATION: &str = "/System/Library/PrivateFrameworks/AccessibilityPlatformTranslation.framework/AccessibilityPlatformTranslation";
/// Beside the developer directory since Xcode 27, inside it before.
const SIMULATOR_KIT: [&str; 2] = [
    "../SharedFrameworks/SimulatorKit.framework/SimulatorKit",
    "Library/PrivateFrameworks/SimulatorKit.framework/SimulatorKit",
];

const PAUSE_WHILE_IT_MOVES: Duration = Duration::from_millis(16);
const PAUSE_AT_REST: Duration = Duration::from_millis(60);
const COMES_TO_REST: Duration = Duration::from_millis(500);
const KEY_PAUSE: Duration = Duration::from_millis(8);
const PRESS: Duration = Duration::from_millis(80);
const ANSWER_LIMIT: Duration = Duration::from_secs(5);
const MAX_ELEMENTS: usize = 2_000;
const MAX_DEPTH: usize = 60;
const BYTES_PER_PIXEL: usize = 4;

const TOUCH_SCREEN: u32 = 0x32;
const HARDWARE: c_int = 0x33;
const HOME: c_int = 0;
const LOCK: c_int = 1;
const DOWN: c_int = 1;
const UP: c_int = 2;
const MOUSE_DOWN: usize = 1;
const MOUSE_UP: usize = 2;
const MOUSE_DRAGGED: usize = 6;

const LEFT_SHIFT: c_int = 225;
const LEFT_COMMAND: c_int = 227;
const LETTER_V: c_int = 25;

type TouchMessage = unsafe extern "C-unwind" fn(
    *const CGPoint,
    *const CGPoint,
    u32,
    usize,
    CGSize,
    u32,
) -> *mut c_void;
type ButtonMessage = unsafe extern "C-unwind" fn(c_int, c_int, c_int) -> *mut c_void;
type KeyMessage = unsafe extern "C-unwind" fn(c_int, c_int) -> *mut c_void;

#[repr(C)]
struct IoSurface {
    _opaque: [u8; 0],
}

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceLock(surface: *const IoSurface, options: u32, seed: *mut u32) -> c_int;
    fn IOSurfaceUnlock(surface: *const IoSurface, options: u32, seed: *mut u32) -> c_int;
    fn IOSurfaceGetBaseAddress(surface: *const IoSurface) -> *const u8;
    fn IOSurfaceGetBytesPerRow(surface: *const IoSurface) -> usize;
    fn IOSurfaceGetWidth(surface: *const IoSurface) -> usize;
    fn IOSurfaceGetHeight(surface: *const IoSurface) -> usize;
    fn IOSurfaceGetSeed(surface: *const IoSurface) -> u32;
    fn IOSurfaceGetPixelFormat(surface: *const IoSurface) -> u32;
}
const READ_ONLY: u32 = 1;
const BGRA: u32 = u32::from_be_bytes(*b"BGRA");

/// The layout of a block without captures that need copying, as given in
/// https://clang.llvm.org/docs/Block-ABI-Apple.html
#[repr(C)]
struct Block {
    isa: *const c_void,
    flags: i32,
    reserved: i32,
    invoke: *const c_void,
    descriptor: *const BlockDescriptor,
    context: *const c_void,
}

#[repr(C)]
struct BlockDescriptor {
    reserved: usize,
    size: usize,
}

unsafe extern "C" {
    static _NSConcreteGlobalBlock: [*const c_void; 32];
}
const IS_GLOBAL: i32 = 1 << 28;
static DESCRIPTOR: BlockDescriptor = BlockDescriptor {
    reserved: 0,
    size: size_of::<Block>(),
};

fn global_block(invoke: *const c_void, context: *const c_void) -> Block {
    Block {
        isa: (&raw const _NSConcreteGlobalBlock).cast(),
        flags: IS_GLOBAL,
        reserved: 0,
        invoke,
        descriptor: &DESCRIPTOR,
        context,
    }
}

struct Exchange {
    device: Retained<AnyObject>,
    queue: *mut AnyObject,
    ask: Block,
    answer: Block,
    state: Mutex<Answers>,
    arrived: Condvar,
}

#[derive(Default)]
struct Answers {
    awaited: usize,
    is_spoiled: bool,
    came: Option<Option<Retained<AnyObject>>>,
}

// SAFETY: `device` takes messages from any thread, the queue is a global one, the
// blocks are never changed once made, and the answers are behind the mutex.
unsafe impl Send for Exchange {}
// SAFETY: as for `Send`.
unsafe impl Sync for Exchange {}
// SAFETY: an answer is handed from the queue's thread to the one that waits for it
// and is used by that one only.
unsafe impl Send for Answers {}

static EXCHANGES: Mutex<Vec<&'static Exchange>> = Mutex::new(Vec::new());

fn unpoisoned<T>(locked: std::sync::LockResult<T>) -> T {
    locked.unwrap_or_else(PoisonError::into_inner)
}

impl Exchange {
    fn open(device: Retained<AnyObject>) -> &'static Exchange {
        // SAFETY: the function takes any priority and flags and returns a queue that
        // is never released.
        let queue = unsafe { dispatch_get_global_queue(0, 0) };
        let exchange: &'static mut Exchange = Box::leak(Box::new(Exchange {
            device,
            queue,
            ask: global_block(ask_the_device as *const c_void, null()),
            answer: global_block(take_the_answer as *const c_void, null()),
            state: Mutex::default(),
            arrived: Condvar::new(),
        }));
        let itself: *const Exchange = exchange;
        exchange.ask.context = itself.cast();
        exchange.answer.context = itself.cast();
        let exchange: &'static Exchange = exchange;
        unpoisoned(EXCHANGES.lock()).push(exchange);
        exchange
    }

    fn token(&'static self) -> Retained<NSString> {
        NSString::from_str(&format!("{:p}", self))
    }

    fn named(token: &NSString) -> Option<&'static Exchange> {
        let token = token.to_string();
        let exchanges = unpoisoned(EXCHANGES.lock());
        exchanges
            .iter()
            .copied()
            .find(|exchange| format!("{:p}", *exchange) == token)
    }

    fn put(&self, request: *mut AnyObject) -> Option<Retained<AnyObject>> {
        let mut state = unpoisoned(self.state.lock());
        if state.is_spoiled {
            return None;
        }
        state.awaited += 1;
        state.came = None;
        drop(state);
        // SAFETY: the selector takes an object, a dispatch queue and a block, and the
        // block lives as long as the program.
        unsafe {
            let handler: *mut AnyObject = (&raw const self.answer).cast_mut().cast();
            let () = msg_send![
                &*self.device,
                sendAccessibilityRequestAsync: request,
                completionQueue: self.queue,
                completionHandler: handler
            ];
        }
        let state = unpoisoned(self.state.lock());
        let (mut state, _) = unpoisoned(self.arrived.wait_timeout_while(
            state,
            ANSWER_LIMIT,
            |state| state.came.is_none(),
        ));
        let came = state.came.take();
        state.is_spoiled = came.is_none();
        came.flatten()
    }

    fn is_spoiled(&self) -> bool {
        unpoisoned(self.state.lock()).is_spoiled
    }
}

unsafe extern "C" {
    fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *mut AnyObject;
}

unsafe extern "C-unwind" fn ask_the_device(
    block: *const Block,
    request: *mut AnyObject,
) -> *mut AnyObject {
    // SAFETY: the block is the `ask` of an exchange, which is never freed.
    let exchange = unsafe { &*(*block).context.cast::<Exchange>() };
    match exchange.put(request) {
        Some(answer) => Retained::autorelease_return(answer),
        None => null_mut(),
    }
}

unsafe extern "C-unwind" fn take_the_answer(block: *const Block, answer: *mut AnyObject) {
    // SAFETY: as in `ask_the_device`; the answer is an object or nil, and retaining it
    // keeps it for the thread that waits.
    let (exchange, answer) = unsafe {
        (
            &*(*block).context.cast::<Exchange>(),
            Retained::retain(answer),
        )
    };
    unpoisoned(exchange.state.lock()).came = Some(answer);
    exchange.arrived.notify_all();
}

struct Delivery {
    handler: Block,
    taken: Mutex<u64>,
    changed: Condvar,
}

// SAFETY: the block is never changed once made, and the count is behind the mutex.
unsafe impl Send for Delivery {}
// SAFETY: as for `Send`.
unsafe impl Sync for Delivery {}

impl Delivery {
    fn open() -> &'static Delivery {
        let delivery: &'static mut Delivery = Box::leak(Box::new(Delivery {
            handler: global_block(count_a_taken_message as *const c_void, null()),
            taken: Mutex::new(0),
            changed: Condvar::new(),
        }));
        let itself: *const Delivery = delivery;
        delivery.handler.context = itself.cast();
        delivery
    }

    fn taken(&self) -> u64 {
        *unpoisoned(self.taken.lock())
    }

    fn wait_past(&self, before: u64, limit: Duration) -> Result<()> {
        let taken = unpoisoned(self.taken.lock());
        let (taken, _) = unpoisoned(
            self.changed
                .wait_timeout_while(taken, limit, |taken| *taken <= before),
        );
        if *taken > before {
            return Ok(());
        }
        Err(Error::new(
            ErrorCode::OutcomeUnknown,
            "シミュレーターが入力を受け取ったか確かめられません",
        ))
    }
}

unsafe extern "C-unwind" fn count_a_taken_message(block: *const Block, _error: *mut AnyObject) {
    // SAFETY: the block is the `handler` of a delivery, which is never freed.
    let delivery = unsafe { &*(*block).context.cast::<Delivery>() };
    *unpoisoned(delivery.taken.lock()) += 1;
    delivery.changed.notify_all();
}

define_class!(
    // SAFETY: NSObject has no rules for subclasses, and this one has no state.
    #[unsafe(super(NSObject))]
    #[name = "NoaSimulatorTranslation"]
    struct Translation;

    impl Translation {
        #[unsafe(method(accessibilityTranslationDelegateBridgeCallbackWithToken:))]
        fn callback(&self, token: &NSString) -> *mut AnyObject {
            match Exchange::named(token) {
                Some(exchange) => (&raw const exchange.ask).cast_mut().cast(),
                None => null_mut(),
            }
        }

        #[unsafe(method(accessibilityTranslationConvertPlatformFrameToSystem:withToken:))]
        fn frame(&self, frame: CGRect, _token: &NSString) -> CGRect {
            frame
        }

        #[unsafe(method(accessibilityTranslationRootParentWithToken:))]
        fn parent(&self, _token: &NSString) -> *mut AnyObject {
            null_mut()
        }
    }
);

struct Library(NonNull<c_void>);

impl Library {
    fn open(path: &Path) -> Result<Library> {
        let name = CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| unavailable("フレームワークのパスが読めません"))?;
        // SAFETY: the name is a C string. The libraries are Apple's and stay loaded.
        let library = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW) };
        NonNull::new(library).map(Library).ok_or_else(|| {
            // SAFETY: dlerror gives a C string or null after a failed dlopen.
            let reason = unsafe { described(libc::dlerror()) };
            unavailable(format!("シミュレーターの部品を読み込めません: {reason}"))
        })
    }

    fn symbol(&self, name: &CStr) -> Result<NonNull<c_void>> {
        // SAFETY: the library stays loaded and the name is a C string.
        NonNull::new(unsafe { libc::dlsym(self.0.as_ptr(), name.as_ptr()) })
            .ok_or_else(|| unknown_version(&name.to_string_lossy()))
    }
}

unsafe fn described(reason: *const c_char) -> String {
    if reason.is_null() {
        return String::new();
    }
    // SAFETY: the caller passes a C string.
    unsafe { CStr::from_ptr(reason) }
        .to_string_lossy()
        .into_owned()
}

fn unknown_version(missing: &str) -> Error {
    unavailable(format!(
        "この Xcode のシミュレーターには接続できません（{missing} がありません）"
    ))
}

fn class(name: &CStr) -> Result<&'static AnyClass> {
    AnyClass::get(name).ok_or_else(|| unknown_version(&name.to_string_lossy()))
}

fn failed(what: &str, error: *mut AnyObject) -> Error {
    // SAFETY: an error out-parameter is nil or an NSError, which describes itself.
    let reason: Option<Retained<NSString>> = unsafe {
        error
            .as_ref()
            .map(|error| msg_send![error, localizedDescription])
    };
    let reason = reason.map(|reason| reason.to_string()).unwrap_or_default();
    unavailable(format!("{what}: {reason}"))
}

fn device_with(developer: &Path, id: &str) -> Result<Retained<AnyObject>> {
    let developer = NSString::from_str(&developer.to_string_lossy());
    let mut error: *mut AnyObject = null_mut();
    // SAFETY: the selectors are those of CoreSimulator's SimServiceContext,
    // SimDeviceSet and SimDevice, with their argument and result types.
    unsafe {
        let context: Option<Retained<AnyObject>> = msg_send![
            class(c"SimServiceContext")?,
            sharedServiceContextForDeveloperDir: &*developer,
            error: &mut error
        ];
        let context = context.ok_or_else(|| failed("CoreSimulator に接続できません", error))?;
        let set: Option<Retained<AnyObject>> =
            msg_send![&*context, defaultDeviceSetWithError: &mut error];
        let set = set.ok_or_else(|| failed("デバイスの一覧を読めません", error))?;
        let devices: Retained<AnyObject> = msg_send![&*set, devices];
        let count: usize = msg_send![&*devices, count];
        for at in 0..count {
            let device: Retained<AnyObject> = msg_send![&*devices, objectAtIndex: at];
            let udid: Retained<AnyObject> = msg_send![&*device, UDID];
            let udid: Retained<NSString> = msg_send![&*udid, UUIDString];
            if udid.to_string() == id {
                return Ok(device);
            }
        }
    }
    Err(Error::new(
        ErrorCode::NotFound,
        "シミュレーターがありません",
    ))
}

pub struct Simulator {
    id: String,
    device: Retained<AnyObject>,
    input: Retained<AnyObject>,
    display: Retained<AnyObject>,
    touch_message: TouchMessage,
    button_message: ButtonMessage,
    key_message: KeyMessage,
    size: (f64, f64),
    shown: Cell<Option<(usize, u32)>>,
    moved: Cell<Instant>,
    exchange: &'static Exchange,
    delivery: &'static Delivery,
    translator: Option<Retained<AnyObject>>,
}

impl Simulator {
    pub fn open(developer: &Path, id: &str) -> Result<Simulator> {
        Library::open(Path::new(CORE_SIMULATOR))?;
        let kit = SIMULATOR_KIT.map(|place| developer.join(place));
        let kit = kit
            .iter()
            .find(|path| path.is_file())
            .ok_or_else(|| unknown_version("SimulatorKit"))?;
        let kit = Library::open(kit)?;
        let device = device_with(developer, id)?;
        let hid = class(c"_TtC12SimulatorKit24SimDeviceLegacyHIDClient")?;
        let mut error: *mut AnyObject = null_mut();
        // SAFETY: the three functions have these C signatures in SimulatorKit, and the
        // selectors are those of its input client and of SimDeviceType.
        unsafe {
            let new: Allocated<AnyObject> = msg_send![hid, alloc];
            let input: Option<Retained<AnyObject>> =
                msg_send![new, initWithDevice: &*device, error: &mut error];
            let input = input.ok_or_else(|| failed("入力を送れません", error))?;
            let kind: Retained<AnyObject> = msg_send![&*device, deviceType];
            let pixels: CGSize = msg_send![&*kind, mainScreenSize];
            let scale: f32 = msg_send![&*kind, mainScreenScale];
            let scale = f64::from(scale.max(1.0));
            Ok(Simulator {
                id: id.into(),
                display: main_display(&device)?,
                exchange: Exchange::open(device.clone()),
                delivery: Delivery::open(),
                device,
                input,
                touch_message: std::mem::transmute::<NonNull<c_void>, TouchMessage>(
                    kit.symbol(c"IndigoHIDMessageForMouseNSEvent")?,
                ),
                button_message: std::mem::transmute::<NonNull<c_void>, ButtonMessage>(
                    kit.symbol(c"IndigoHIDMessageForButton")?,
                ),
                key_message: std::mem::transmute::<NonNull<c_void>, KeyMessage>(
                    kit.symbol(c"IndigoHIDMessageForKeyboardArbitrary")?,
                ),
                size: (pixels.width / scale, pixels.height / scale),
                shown: Cell::new(None),
                moved: Cell::new(Instant::now()),
                translator: None,
            })
        }
    }

    fn check_runs(&self) -> Result<()> {
        const BOOTED: usize = 3;
        // SAFETY: SimDevice's state is an unsigned long.
        let state: usize = unsafe { msg_send![&*self.device, state] };
        if state == BOOTED {
            return Ok(());
        }
        Err(Error::new(
            ErrorCode::Conflict,
            "シミュレーターが終了しました",
        ))
    }

    fn send(&self, message: *mut c_void) -> Result<()> {
        self.check_runs()?;
        if message.is_null() {
            return Ok(());
        }
        let before = self.delivery.taken();
        // SAFETY: the message was made by SimulatorKit with malloc, and the client
        // frees it after sending. The block lives as long as the program.
        unsafe {
            let handler: *mut AnyObject = (&raw const self.delivery.handler).cast_mut().cast();
            let () = msg_send![
                &*self.input,
                sendWithMessage: message,
                freeWhenDone: true,
                completionQueue: self.exchange.queue,
                completion: handler
            ];
        }
        self.delivery.wait_past(before, ANSWER_LIMIT)
    }

    fn turn_key(&self, usage: c_int, way: c_int) -> Result<()> {
        // SAFETY: the function takes any key usage and direction.
        self.send(unsafe { (self.key_message)(usage, way) })?;
        thread::sleep(KEY_PAUSE);
        Ok(())
    }

    fn stroke(&self, usage: c_int, held: Option<c_int>) -> Result<()> {
        if let Some(held) = held {
            self.turn_key(held, DOWN)?;
        }
        self.turn_key(usage, DOWN)?;
        self.turn_key(usage, UP)?;
        match held {
            Some(held) => self.turn_key(held, UP),
            None => Ok(()),
        }
    }

    fn copy(&self, seen: Option<(usize, u32)>) -> Result<Option<Rgba>> {
        self.check_runs()?;
        // SAFETY: the display answered to this selector when it was found.
        let surface: Option<Retained<AnyObject>> =
            unsafe { msg_send![&*self.display, framebufferSurface] };
        let surface = surface.ok_or_else(|| unavailable("画面がまだ描かれていません"))?;
        let pixels: *const IoSurface = Retained::as_ptr(&surface).cast();
        // SAFETY: `surface` is retained until the end, an IOSurface object is an
        // IOSurfaceRef, and its memory is read only between lock and unlock, within
        // the size it tells.
        unsafe {
            let now = (pixels as usize, IOSurfaceGetSeed(pixels));
            if seen == Some(now) {
                return Ok(None);
            }
            if IOSurfaceGetPixelFormat(pixels) != BGRA {
                return Err(unavailable("画面の画素の形式に対応していません"));
            }
            if IOSurfaceLock(pixels, READ_ONLY, null_mut()) != 0 {
                return Err(unavailable("画面を読めません"));
            }
            let (width, height) = (IOSurfaceGetWidth(pixels), IOSurfaceGetHeight(pixels));
            let row = IOSurfaceGetBytesPerRow(pixels);
            let bytes = std::slice::from_raw_parts(IOSurfaceGetBaseAddress(pixels), row * height);
            let image = rgba_of(bytes, row, width, height);
            IOSurfaceUnlock(pixels, READ_ONLY, null_mut());
            self.shown.set(Some(now));
            self.moved.set(Instant::now());
            Ok(Some(image))
        }
    }

    fn translator(&mut self) -> Result<Retained<AnyObject>> {
        if let Some(translator) = &self.translator {
            return Ok(translator.clone());
        }
        Library::open(Path::new(TRANSLATION))?;
        let kind = class(c"AXPTranslator")?;
        // SAFETY: the translator is a shared object that takes its delegate weakly;
        // the only delegate is made once and never released.
        let translator = unsafe {
            let translator: Option<Retained<AnyObject>> = msg_send![kind, sharedInstance];
            let translator = translator.ok_or_else(|| unknown_version("AXPTranslator"))?;
            let () = msg_send![&*translator, setBridgeTokenDelegate: translation()];
            translator
        };
        Ok(self.translator.insert(translator).clone())
    }
}

struct Shared(Retained<Translation>);
// SAFETY: the class has no state, so that it can be used from any thread.
unsafe impl Send for Shared {}
// SAFETY: as for `Send`.
unsafe impl Sync for Shared {}

fn translation() -> &'static Translation {
    static ONLY: OnceLock<Shared> = OnceLock::new();
    // SAFETY: `new` is NSObject's.
    &ONLY
        .get_or_init(|| {
            Shared(unsafe { msg_send![<Translation as objc2::ClassType>::class(), new] })
        })
        .0
}

fn main_display(device: &AnyObject) -> Result<Retained<AnyObject>> {
    let mut largest: Option<(usize, Retained<AnyObject>)> = None;
    // SAFETY: the selectors are those of SimDevice, its IO client and its ports. A
    // descriptor is asked for a surface only if it says that it has one.
    unsafe {
        let io: Option<Retained<AnyObject>> = msg_send![device, io];
        let io = io.ok_or_else(|| unavailable("シミュレーターが起動していません"))?;
        let ports: Retained<AnyObject> = msg_send![&*io, ioPorts];
        let count: usize = msg_send![&*ports, count];
        for at in 0..count {
            let port: Retained<AnyObject> = msg_send![&*ports, objectAtIndex: at];
            let display: Option<Retained<AnyObject>> = msg_send![&*port, descriptor];
            let Some(display) = display else { continue };
            let shows: bool =
                msg_send![&*display, respondsToSelector: objc2::sel!(framebufferSurface)];
            if !shows {
                continue;
            }
            let surface: Option<Retained<AnyObject>> = msg_send![&*display, framebufferSurface];
            let Some(surface) = surface else { continue };
            let width = IOSurfaceGetWidth(Retained::as_ptr(&surface).cast());
            if largest.as_ref().is_none_or(|(widest, _)| width > *widest) {
                largest = Some((width, display));
            }
        }
    }
    largest
        .map(|(_, display)| display)
        .ok_or_else(|| unavailable("シミュレーターの画面がありません"))
}

fn rgba_of(bgra: &[u8], row: usize, width: usize, height: usize) -> Rgba {
    let mut pixels = vec![255; width * height * BYTES_PER_PIXEL];
    let rows = pixels.chunks_exact_mut(width * BYTES_PER_PIXEL);
    for (to, from) in rows.zip(bgra.chunks(row)) {
        let to = to.chunks_exact_mut(BYTES_PER_PIXEL);
        for (to, from) in to.zip(from.chunks_exact(BYTES_PER_PIXEL)) {
            to[..3].copy_from_slice(&[from[2], from[1], from[0]]);
        }
    }
    Rgba {
        width: width as u32,
        height: height as u32,
        pixels,
    }
}

impl Phone for Simulator {
    fn size(&self) -> (f64, f64) {
        self.size
    }

    fn picture(&mut self) -> Result<Rgba> {
        self.copy(None)?
            .ok_or_else(|| unavailable("画面を読めません"))
    }

    fn new_picture(&mut self) -> Result<Option<Rgba>> {
        autoreleasepool(|_| self.copy(self.shown.get()))
    }

    fn pause(&self) -> Duration {
        match self.moved.get().elapsed() < COMES_TO_REST {
            true => PAUSE_WHILE_IT_MOVES,
            false => PAUSE_AT_REST,
        }
    }

    fn touch(&mut self, touch: Touch, (x, y): (f64, f64)) -> Result<()> {
        let at = CGPoint::new(x / self.size.0, y / self.size.1);
        let kind = match touch {
            Touch::Down => MOUSE_DOWN,
            Touch::Move => MOUSE_DRAGGED,
            Touch::Up => MOUSE_UP,
        };
        let whole = CGSize::new(1.0, 1.0);
        // SAFETY: the function reads the first point and takes null for no second one.
        // It returns null for a move too soon after the last one.
        self.send(unsafe { (self.touch_message)(&at, null(), TOUCH_SCREEN, kind, whole, 0) })
    }

    fn press(&mut self, button: Button) -> Result<()> {
        let source = match button {
            Button::Home => HOME,
            Button::Lock => LOCK,
            Button::Back => {
                return Err(Error::new(
                    ErrorCode::InvalidRequest,
                    "iOS には戻るボタンがありません",
                ));
            }
        };
        // SAFETY: the function takes any button, direction and target.
        self.send(unsafe { (self.button_message)(source, DOWN, HARDWARE) })?;
        thread::sleep(PRESS);
        // SAFETY: as above.
        self.send(unsafe { (self.button_message)(source, UP, HARDWARE) })
    }

    fn key(&mut self, key: Key) -> Result<()> {
        let usage = match key {
            Key::Enter => 40,
            Key::Escape => 41,
            Key::Backspace => 42,
            Key::Tab => 43,
            Key::Right => 79,
            Key::Left => 80,
            Key::Down => 81,
            Key::Up => 82,
        };
        self.stroke(usage, None)
    }

    fn type_keys(&mut self, text: &str) -> Result<()> {
        for typed in text.chars() {
            let (usage, is_shifted) = key_of(typed).ok_or_else(|| {
                Error::new(
                    ErrorCode::InvalidRequest,
                    format!("キーにない文字です: {typed}"),
                )
            })?;
            self.stroke(usage, is_shifted.then_some(LEFT_SHIFT))?;
        }
        Ok(())
    }

    fn insert(&mut self, text: &str) -> Result<()> {
        self.check_runs()?;
        simctl::put_on_the_pasteboard(&self.id, text)?;
        self.stroke(LETTER_V, Some(LEFT_COMMAND))
    }

    fn elements(&mut self) -> Result<Vec<Element>> {
        self.check_runs()?;
        if self.exchange.is_spoiled() {
            self.exchange = Exchange::open(self.device.clone());
        }
        let translator = self.translator()?;
        let token = self.exchange.token();
        let elements = autoreleasepool(|_| {
            let mut elements = Vec::new();
            // SAFETY: the selectors are those of AXPTranslator, and the application is
            // retained while its elements are read.
            unsafe {
                let front: Option<Retained<AnyObject>> = msg_send![
                    &*translator,
                    frontmostApplicationWithDisplayId: 0u32,
                    bridgeDelegateToken: &*token
                ];
                let front = front?;
                let () = msg_send![&*front, setBridgeDelegateToken: &*token];
                let root: Option<Retained<AnyObject>> =
                    msg_send![&*translator, macPlatformElementFromTranslation: &*front];
                read(&*root?, &token, 0, &mut elements);
            }
            Some(elements)
        });
        if self.exchange.is_spoiled() {
            return Err(Error::new(
                ErrorCode::Timeout,
                "アプリが要素の問い合わせに答えませんでした",
            ));
        }
        let elements = elements
            .filter(|elements| !elements.is_empty())
            .ok_or_else(|| unavailable("前面にあるアプリの要素を読めません"))?;
        check_upright(elements.first(), self.size)?;
        Ok(on_screen(elements, self.size))
    }
}

/// # Safety
/// `element` is an AXPMacPlatformElement.
unsafe fn read(element: &AnyObject, token: &NSString, depth: usize, into: &mut Vec<Element>) {
    if depth > MAX_DEPTH || into.len() >= MAX_ELEMENTS {
        return;
    }
    let told = |text: Option<Retained<NSString>>| {
        text.map(|text| text.to_string())
            .filter(|text| !text.is_empty())
    };
    // SAFETY: the element answers to NSAccessibility's methods, whose types these are.
    // Its value may be of any class, and every object describes itself.
    let children: Option<Retained<AnyObject>> = unsafe {
        let translation: Option<Retained<AnyObject>> = msg_send![element, translation];
        if let Some(translation) = translation {
            let () = msg_send![&*translation, setBridgeDelegateToken: token];
        }
        let role = told(msg_send![element, accessibilityRole]).unwrap_or_default();
        let value: Option<Retained<AnyObject>> = msg_send![element, accessibilityValue];
        let frame: CGRect = msg_send![element, accessibilityFrame];
        into.push(Element {
            role: role.strip_prefix("AX").unwrap_or(&role).into(),
            label: told(msg_send![element, accessibilityLabel]),
            value: value.and_then(|value| told(msg_send![&*value, description])),
            id: told(msg_send![element, accessibilityIdentifier]),
            rect: CssRect {
                x: frame.origin.x,
                y: frame.origin.y,
                width: frame.size.width,
                height: frame.size.height,
            },
            enabled: msg_send![element, isAccessibilityEnabled],
            depth,
        });
        msg_send![element, accessibilityChildren]
    };
    let Some(children) = children else { return };
    // SAFETY: the children are an array of elements of the same class.
    unsafe {
        let count: usize = msg_send![&*children, count];
        for at in 0..count {
            let child: Retained<AnyObject> = msg_send![&*children, objectAtIndex: at];
            read(&child, token, depth + 1, into);
        }
    }
}

/// The key of a US keyboard that types a character, and whether with shift. Usages are
/// those of the keyboard page of the USB HID usage tables.
fn key_of(typed: char) -> Option<(c_int, bool)> {
    const BESIDE_THE_LETTERS: [(char, char, c_int); 11] = [
        ('-', '_', 45),
        ('=', '+', 46),
        ('[', '{', 47),
        (']', '}', 48),
        ('\\', '|', 49),
        (';', ':', 51),
        ('\'', '"', 52),
        ('`', '~', 53),
        (',', '<', 54),
        ('.', '>', 55),
        ('/', '?', 56),
    ];
    const SHIFTED_DIGITS: &str = "!@#$%^&*()";
    let after = |first: c_int, at: usize| first + at as c_int;
    match typed {
        'a'..='z' => Some((after(4, typed as usize - 'a' as usize), false)),
        'A'..='Z' => Some((after(4, typed as usize - 'A' as usize), true)),
        '1'..='9' => Some((after(30, typed as usize - '1' as usize), false)),
        '0' => Some((39, false)),
        '\n' => Some((40, false)),
        '\t' => Some((43, false)),
        ' ' => Some((44, false)),
        _ => SHIFTED_DIGITS
            .find(typed)
            .map(|at| (after(30, at), true))
            .or_else(|| {
                let mut keys = BESIDE_THE_LETTERS.into_iter();
                keys.find_map(|(plain, shifted, usage)| {
                    (typed == plain || typed == shifted).then_some((usage, typed == shifted))
                })
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_printable_ascii_character_has_a_key_of_its_own() {
        let printable = (b' '..=b'~').map(char::from);
        let mut keys: Vec<_> = printable.map(|typed| key_of(typed).unwrap()).collect();
        assert_eq!(keys.len(), 95);
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), 95);
        assert_eq!(key_of('a'), Some((4, false)));
        assert_eq!(key_of(')'), Some((39, true)));
        assert_eq!(key_of('あ'), None);
    }

    #[test]
    fn rows_are_read_without_what_pads_them() {
        let bgra = [
            3, 2, 1, 0, 6, 5, 4, 0, 99, 99, 99, 99, 9, 8, 7, 0, 12, 11, 10, 0, 99, 99, 99, 99,
        ];
        let image = rgba_of(&bgra, 12, 2, 2);
        assert_eq!(
            image.pixels,
            [1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255]
        );
    }

    #[test]
    fn an_answer_reaches_the_one_who_asked_through_the_blocks() {
        let device: Retained<AnyObject> = NSString::from_str("device").into();
        let exchange = Exchange::open(device);
        assert!(std::ptr::eq(
            Exchange::named(&exchange.token()).unwrap(),
            exchange
        ));
        assert!(Exchange::named(&NSString::from_str("0x0")).is_none());
        let answer: Retained<AnyObject> = NSString::from_str("answer").into();
        // SAFETY: the block is the exchange's own and the answer is an object.
        unsafe { take_the_answer(&exchange.answer, Retained::as_ptr(&answer).cast_mut()) };
        let came = unpoisoned(exchange.state.lock()).came.take().flatten();
        assert!(came.is_some_and(|came| Retained::as_ptr(&came) == Retained::as_ptr(&answer)));
    }

    #[test]
    fn a_message_counts_as_sent_once_the_simulator_has_taken_it() {
        let delivery = Delivery::open();
        let before = delivery.taken();
        let error = delivery.wait_past(before, Duration::from_millis(20));
        assert_eq!(error.unwrap_err().code, ErrorCode::OutcomeUnknown);
        let taker = thread::spawn(|| {
            thread::sleep(Duration::from_millis(50));
            // SAFETY: the block is the delivery's own, and nil is no error.
            unsafe { count_a_taken_message(&delivery.handler, null_mut()) };
        });
        assert_eq!(delivery.wait_past(before, Duration::from_secs(20)), Ok(()));
        taker.join().unwrap();
        assert!(delivery.wait_past(before, Duration::ZERO).is_ok());
    }
}
