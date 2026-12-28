//! The recorder window, the only window soundCLI has. It never opens a
//! microphone: its button starts and stops the process that records, and the
//! window shows whatever that process notes, whoever started it.
use super::{
    HOME, Wish, busy, lock, now,
    panel::{self, Needle, Phase, Touch, View},
    place,
};
use crate::{audition::paint::Align, command, files};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::HashMap,
    ptr::{null, null_mut},
    sync::mpsc::{Receiver, Sender, channel},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::DwmSetWindowAttribute, Gdi::*},
    System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::*, HiDpi::*, Input::KeyboardAndMouse::EnableWindow, WindowsAndMessaging::*},
};

const CLASS: &str = "soundcli.recorder";
const TITLE: &str = "soundCLI recorder";
/// Work that waits until Windows has finished with a message.
const ACTION: u32 = WM_APP + 1;
const PRESS: usize = 101;
const MENU: usize = 102;
const CLOSE: usize = 103;
const RESIZE: usize = 104;
/// Entries of the menu: the folder, then one per microphone.
const FOLDER: usize = 1;
const INPUTS: usize = 10;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// A picture in memory that is copied to the window.
struct Back {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    size: (i32, i32),
}
impl Back {
    fn new(w: i32, h: i32) -> Option<Self> {
        // SAFETY: the bitmap stays selected until this value is dropped, and
        // its memory belongs to it for exactly that long.
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() },
                ..Default::default()
            };
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() {
                DeleteDC(dc);
                return None;
            }
            Some(Self { dc, bitmap, old: SelectObject(dc, bitmap), bits: bits.cast(), size: (w, h) })
        }
    }
    /// The pixels as blue, green, red and an unused byte.
    fn pixels(&mut self) -> &mut [u8] {
        // SAFETY: the section holds four bytes per pixel, and GDI has finished
        // writing after the flush.
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (self.size.0 * self.size.1 * 4) as usize)
        }
    }
}
impl Drop for Back {
    fn drop(&mut self) {
        // SAFETY: all three were made by `new` and are used nowhere else.
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

/// What is on the screen. Windows may ask for it at any time, even in the
/// middle of a change, so it only ever sees a finished picture.
struct Screen {
    view: View,
    touch: Touch,
    dpi: u32,
    /// Height and text size of the words.
    words: (i32, i32),
    fonts: HashMap<(i32, bool), HFONT>,
    back: Option<Back>,
}
thread_local! {
    static SCREEN: RefCell<Screen> = RefCell::new(Screen { view: View::default(), touch: Touch::default(), dpi: 96, words: (0, 0), fonts: HashMap::new(), back: None });
}
impl Screen {
    fn px(&self, n: i32) -> i32 {
        (n * self.dpi as i32 + 48) / 96
    }
    fn font(&mut self, size: i32, bold: bool) -> HFONT {
        let height = -self.px(size);
        // SAFETY: the name outlives the call. Fonts live as long as the window.
        *self.fonts.entry((size, bold)).or_insert_with(|| unsafe {
            CreateFontW(height, 0, 0, 0, if bold { 600 } else { 400 }, 0, 0, 0, DEFAULT_CHARSET as _, 0, 0, CLEARTYPE_QUALITY as _, 0, wide("Segoe UI").as_ptr())
        })
    }
    fn forget_fonts(&mut self) {
        // SAFETY: no font stays selected after drawing.
        self.fonts.drain().for_each(|(_, f)| unsafe {
            DeleteObject(f);
        });
    }
    /// Height and text size of the words, no higher than `most`. Smaller text is
    /// better than lines that break in the wrong place, up to a point.
    fn measure(&mut self, words: &str, most: i32) -> (i32, i32) {
        if words.trim().is_empty() {
            return (0, 0);
        }
        let (text, room) = (wide(words), self.px(panel::WORDS[0] - 2 * panel::WORDS[1]));
        let sizes = [19, 17, 15, 13];
        let found = sizes.map(|size| {
            let font = self.font(size, false);
            let size_of = |how| {
                let mut r = RECT { left: 0, top: 0, right: room, bottom: 0 };
                // SAFETY: the device context is made and released here.
                unsafe {
                    let dc = CreateCompatibleDC(null_mut());
                    let old = SelectObject(dc, font);
                    DrawTextW(dc, text.as_ptr(), -1, &mut r, DT_CALCRECT | DT_NOPREFIX | how);
                    SelectObject(dc, old);
                    DeleteDC(dc);
                }
                (r.right, r.bottom * 96 / self.dpi as i32 + 1)
            };
            (size_of(DT_WORDBREAK).1, size_of(0).0 <= room, size)
        });
        let fits = |f: &&(i32, bool, i32)| f.0 <= most;
        let best = found[..3].iter().filter(fits).find(|f| f.1).or_else(|| found.iter().find(fits));
        best.map_or((most, sizes[3]), |f| (f.0, f.2))
    }
    /// Draw everything anew into memory.
    fn draw(&mut self) {
        let Ok(c) = panel::shapes(&self.view, self.touch, self.dpi as f32 / 96., self.words.0) else { return };
        let size = c.size();
        if self.back.as_ref().is_none_or(|b| b.size != size) {
            self.back = Back::new(size.0, size.1);
        }
        let list = panel::texts(&self.view, self.words.0, self.words.1);
        let fonts: Vec<HFONT> = list.iter().map(|t| self.font(t.size, t.bold)).collect();
        let areas: Vec<RECT> = list
            .iter()
            .map(|t| RECT { left: self.px(t.area[0]), top: self.px(t.area[1]), right: self.px(t.area[0] + t.area[2]), bottom: self.px(t.area[1] + t.area[3]) })
            .collect();
        let Some(b) = &mut self.back else { return };
        for (o, p) in b.pixels().as_chunks_mut::<4>().0.iter_mut().zip(c.img.pixels()) {
            (o[0], o[1], o[2]) = (p.0[2], p.0[1], p.0[0]);
        }
        for ((t, font), mut area) in list.iter().zip(fonts).zip(areas) {
            let how = match t.align {
                Align::Left => DT_LEFT,
                Align::Middle => DT_CENTER,
                Align::Right => DT_RIGHT,
            } | if t.wrap { DT_WORDBREAK } else { DT_SINGLELINE | DT_VCENTER }
                | DT_NOPREFIX
                | DT_END_ELLIPSIS;
            let [r, g, blue] = t.color.map(u32::from);
            // SAFETY: the context is ours, and the font is taken out again.
            unsafe {
                let old = SelectObject(b.dc, font);
                SetBkMode(b.dc, TRANSPARENT as _);
                SetTextColor(b.dc, blue << 16 | g << 8 | r);
                DrawTextW(b.dc, wide(&t.text).as_ptr(), -1, &mut area, how);
                SelectObject(b.dc, old);
            }
        }
    }
    /// Copy a part of the picture. `at` is its corner in the picture.
    fn copy(&self, to: HDC, at: [i32; 4]) {
        if let Some(b) = &self.back {
            // SAFETY: both contexts are valid during the call.
            unsafe {
                BitBlt(to, 0, 0, at[2], at[3], b.dc, at[0], at[1], SRCCOPY);
            }
        }
    }
}

/// Answer Windows. Anything that takes time or changes the window is left to
/// the main loop.
unsafe extern "system" fn answer(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let later = |what: usize| unsafe {
        PostMessageW(hwnd, ACTION, what, 0);
    };
    // SAFETY: called by Windows with a live window. The pointers behind `l`
    // are valid for the messages that carry one.
    unsafe {
        match msg {
            WM_ERASEBKGND => return 1,
            WM_PAINT => {
                let mut p = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut p);
                SCREEN.with_borrow(|s| s.copy(dc, s.back.as_ref().map_or([0; 4], |b| [0, 0, b.size.0, b.size.1])));
                EndPaint(hwnd, &p);
                return 0;
            }
            // Somebody wants the picture for themselves, such as a screen reader.
            WM_PRINTCLIENT => SCREEN.with_borrow(|s| s.copy(w as HDC, s.back.as_ref().map_or([0; 4], |b| [0, 0, b.size.0, b.size.1]))),
            WM_DRAWITEM if l != 0 => {
                let d = &*(l as *const DRAWITEMSTRUCT);
                let touch = Touch { pressed: d.itemState & ODS_SELECTED != 0, focus: d.itemState & ODS_FOCUS != 0 && d.itemState & ODS_NOFOCUSRECT == 0 };
                SCREEN.with_borrow_mut(|s| {
                    if s.touch != touch {
                        s.touch = touch;
                        s.draw();
                        InvalidateRect(hwnd, null(), 0);
                    }
                    s.copy(d.hDC, panel::BUTTON.map(|n| s.px(n)));
                });
                return 1;
            }
            // Return on a window with one button means that button.
            WM_COMMAND if w & 0xffff == PRESS || w & 0xffff == IDOK as usize => later(PRESS),
            WM_COMMAND => {}
            WM_CONTEXTMENU => later(MENU),
            WM_DPICHANGED if l != 0 => {
                let r = &*(l as *const RECT);
                SetWindowPos(hwnd, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                later(RESIZE);
            }
            WM_CLOSE => later(CLOSE),
            WM_DESTROY => PostQuitMessage(0),
            _ => return DefWindowProcW(hwnd, msg, w, l),
        }
    }
    0
}

/// A red dot on the dark ground of the window.
fn icon(size: i32) -> HICON {
    let s = size as f32;
    let draw = |ground: [u8; 3], dot: Option<[u8; 3]>| -> Option<crate::audition::paint::Canvas> {
        let mut c = crate::audition::paint::Canvas::new(size as u32, size as u32).ok()?;
        c.rect(0, 0, size, size, if dot.is_some() { ground } else { [0; 3] });
        match dot {
            Some(d) => c.round(s * 0.24, s * 0.24, s * 0.52, s * 0.52, s, d),
            None => c.round(0., 0., s, s, s * 0.24, ground),
        }
        Some(c)
    };
    let (Some(art), Some(shape), Some(mut b)) = (draw([16, 26, 41], Some([228, 62, 82])), draw([255; 3], None), Back::new(size, size)) else { return null_mut() };
    for (o, (p, a)) in b.pixels().as_chunks_mut::<4>().0.iter_mut().zip(art.img.pixels().zip(shape.img.pixels())) {
        o.copy_from_slice(&[p.0[2], p.0[1], p.0[0], a.0[0]]);
    }
    // SAFETY: CreateIconIndirect copies both bitmaps.
    unsafe {
        let mask = CreateBitmap(size, size, 1, 1, null());
        let made = CreateIconIndirect(&ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: b.bitmap });
        DeleteObject(mask);
        made
    }
}

struct Window {
    hwnd: HWND,
    button: HWND,
}
const STYLE: u32 = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
impl Window {
    fn new() -> Result<Self> {
        // SAFETY: everything belongs to this thread until WM_DESTROY.
        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let own = GetModuleHandleW(null());
            let class = wide(CLASS);
            let c =
                WNDCLASSW { lpfnWndProc: Some(answer), hInstance: own, hCursor: LoadCursorW(null_mut(), IDC_ARROW), lpszClassName: class.as_ptr(), ..Default::default() };
            ensure!(RegisterClassW(&c) != 0, "Windows refused the window class");
            let hwnd = CreateWindowExW(0, class.as_ptr(), wide(TITLE).as_ptr(), STYLE, CW_USEDEFAULT, CW_USEDEFAULT, 300, 200, null_mut(), null_mut(), own, null());
            ensure!(!hwnd.is_null(), "Windows refused the window");
            let dark = 1i32;
            DwmSetWindowAttribute(hwnd, 20, (&raw const dark).cast(), 4);
            for (kind, size) in [(ICON_SMALL, 16), (ICON_BIG, 32)] {
                SendMessageW(hwnd, WM_SETICON, kind as usize, icon(size * GetDpiForWindow(hwnd) as i32 / 96) as isize);
            }
            let button = CreateWindowExW(
                0,
                wide("BUTTON").as_ptr(),
                wide("Record").as_ptr(),
                WS_VISIBLE | WS_CHILD | WS_TABSTOP | BS_OWNERDRAW as u32,
                0,
                0,
                10,
                10,
                hwnd,
                PRESS as HMENU,
                own,
                null(),
            );
            ensure!(!button.is_null(), "Windows refused the button");
            ensure!(SetTimer(hwnd, 1, 50, None) != 0, "Windows refused the clock of the window");
            Ok(Self { hwnd, button })
        }
    }
    /// Fit the window to the words and the resolution. `centre` puts it into
    /// the middle of the screen.
    fn fit(&self, words: &str, centre: bool) {
        // SAFETY: the window is alive. All structures are plain values.
        unsafe {
            let dpi = GetDpiForWindow(self.hwnd).max(96);
            let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            GetMonitorInfoW(MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST), &mut m);
            let high = (m.rcWork.bottom - m.rcWork.top).max(400);
            let (w, h, button) = SCREEN.with_borrow_mut(|s| {
                if s.dpi != dpi {
                    s.forget_fonts();
                    s.dpi = dpi;
                }
                let (tall, size) = s.measure(words, high * 96 / dpi as i32 * 7 / 10 - panel::HEIGHT);
                s.words = (tall, size);
                (s.px(panel::WIDTH), s.px(panel::height(tall)), panel::BUTTON.map(|n| s.px(n)))
            });
            let mut r = RECT { left: 0, top: 0, right: w, bottom: h };
            AdjustWindowRectExForDpi(&mut r, STYLE, 0, 0, dpi);
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            let mut now = RECT::default();
            GetWindowRect(self.hwnd, &mut now);
            let (x, y) = if centre {
                ((m.rcWork.left + m.rcWork.right - w) / 2, (m.rcWork.top + m.rcWork.bottom - h) / 2)
            } else {
                (now.left, now.top.min(m.rcWork.bottom - h).max(m.rcWork.top))
            };
            SetWindowPos(self.hwnd, null_mut(), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
            SetWindowPos(self.button, null_mut(), button[0], button[1], button[2], button[3], SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
    fn show(&self, v: &View) {
        let same = SCREEN.with_borrow_mut(|s| {
            let same = s.view == *v && s.back.is_some();
            if !same {
                s.view = v.clone();
                s.draw();
            }
            same
        });
        if same {
            return;
        }
        let (label, enabled) = v.button();
        let title = if v.phase == Phase::Recording { format!("Recording – {TITLE}") } else { TITLE.to_owned() };
        // SAFETY: strings outlive the calls. The picture is finished and free.
        unsafe {
            SetWindowTextW(self.button, wide(label).as_ptr());
            EnableWindow(self.button, enabled.into());
            SetWindowTextW(self.hwnd, wide(&title).as_ptr());
            InvalidateRect(self.hwnd, null(), 0);
            InvalidateRect(self.button, null(), 0);
        }
    }
}

/// Results of work that was done beside the window.
enum News {
    Inputs(Result<Value>),
    Started(Result<Value>),
}
struct App {
    window: Window,
    /// Takes from before this moment are history.
    since: u64,
    request: u64,
    wish: Wish,
    /// The microphone chosen in the menu, by id.
    device: Option<String>,
    /// Id and name of all microphones, the usual one first.
    inputs: Option<Vec<(String, String)>>,
    asked: Instant,
    tell: Sender<News>,
    news: Receiver<News>,
    starting: bool,
    closing: bool,
    error: Option<String>,
    phase: Phase,
    needle: Needle,
    last: Instant,
}
impl App {
    fn ask_inputs(&mut self) {
        self.asked = Instant::now();
        let tell = self.tell.clone();
        std::thread::spawn(move || tell.send(News::Inputs(super::devices())));
    }
    /// The microphone that will be used, by its place in the list.
    fn chosen(&self) -> Option<usize> {
        let l = self.inputs.as_ref()?;
        let wanted = self.device.as_ref().or(self.wish.device.as_ref());
        wanted.and_then(|w| l.iter().position(|(i, n)| i == w || n.to_lowercase().contains(&w.to_lowercase()))).or((!l.is_empty()).then_some(0))
    }
    fn tick(&mut self) {
        while let Ok(n) = self.news.try_recv() {
            match n {
                News::Inputs(l) => {
                    let list = l.ok().and_then(|v| v["inputs"].as_array().cloned()).unwrap_or_default();
                    self.inputs = Some(
                        list.iter()
                            .filter(|d| d["problem"].is_null())
                            .map(|d| (d["id"].as_str().unwrap_or_default().into(), d["name"].as_str().unwrap_or_default().into()))
                            .collect(),
                    );
                }
                News::Started(r) => {
                    self.starting = false;
                    self.error = r.err().map(|e| format!("{e:#}"));
                }
            }
        }
        if let Some((since, wish)) = super::request().filter(|r| r.0 != self.request) {
            // Whoever asked for something new wants to see it, not the last take.
            (self.request, self.since, self.error) = (since, self.since.max(since), None);
            self.window.fit(wish.say.as_deref().unwrap_or(""), false);
            self.wish = wish;
        }
        let state = super::state().filter(|v| busy(v) || v["since"].as_u64() >= Some(self.since));
        let running = state.as_ref().is_some_and(busy);
        let name = self.inputs.as_ref().map(|l| self.chosen().map_or("", |i| &l[i].1).to_owned());
        let said = |status: &str, message: &str| json!({"status": status, "message": message});
        let shown = if self.starting && !running { Some(said("starting", "")) } else { self.error.as_ref().filter(|_| !running).map(|e| said("failed", e)).or(state) };
        let mut v = panel::view(shown.as_ref(), &self.wish, name.as_deref());
        self.needle.follow(&mut v, self.last.elapsed().as_secs_f64());
        self.last = Instant::now();
        self.phase = v.phase;
        self.window.show(&v);
        // A microphone may be connected later.
        if !v.phase.live() && self.asked.elapsed() > Duration::from_secs(5) {
            self.ask_inputs();
        }
        if self.closing {
            if running {
                let _ = super::ask_to_stop();
            } else if !self.starting {
                // SAFETY: the window is ours and alive.
                unsafe {
                    DestroyWindow(self.window.hwnd);
                }
            }
        }
    }
    fn press(&mut self) {
        match self.phase {
            Phase::Counting | Phase::Recording => {
                let _ = super::ask_to_stop();
            }
            Phase::Ready | Phase::Saved if !self.starting => {
                let mut wish = self.wish.clone();
                if let (Some(i), Some(l)) = (self.chosen(), &self.inputs) {
                    wish.device = Some(l[i].0.clone());
                }
                (self.starting, self.error) = (true, None);
                let tell = self.tell.clone();
                std::thread::spawn(move || tell.send(News::Started(super::start(&wish))));
            }
            _ => {}
        }
    }
    /// Right click: which microphone, and where the takes are.
    fn menu(&mut self) {
        let free = !self.phase.live();
        let list = self.inputs.clone().unwrap_or_default();
        // SAFETY: the menu is made, shown and destroyed here.
        let picked = unsafe {
            let m = CreatePopupMenu();
            for (i, (_, name)) in list.iter().enumerate() {
                let on = if self.chosen() == Some(i) { MF_CHECKED } else { 0 } | if free { 0 } else { MF_GRAYED };
                AppendMenuW(m, MF_STRING | on, INPUTS + i, wide(&name.replace('&', "&&")).as_ptr());
            }
            AppendMenuW(m, MF_SEPARATOR, 0, null());
            AppendMenuW(m, MF_STRING, FOLDER, wide("Open the folder of recordings").as_ptr());
            let mut p = POINT::default();
            GetCursorPos(&mut p);
            SetForegroundWindow(self.window.hwnd);
            let picked = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, 0, self.window.hwnd, null()) as usize;
            DestroyMenu(m);
            picked
        };
        if picked == FOLDER {
            if let Ok(d) = files::folder(files::TAKES).and_then(|d| Ok(std::path::absolute(d)?)) {
                let _ = command("explorer.exe").arg(d).spawn();
            }
        } else if let Some((id, _)) = picked.checked_sub(INPUTS).and_then(|i| list.get(i)) {
            self.device = Some(id.clone());
            let _ = files::write(place("window.json"), &self.memory());
        }
    }
    /// Where the window is for others, and what it remembers for itself.
    fn memory(&self) -> Value {
        json!({"window": self.window.hwnd as isize, "device": self.device})
    }
}

/// Bring the window of this project to the front.
pub fn raise() {
    let Some(h) = files::read(place("window.json")).ok().and_then(|v| v["window"].as_i64()) else { return };
    let hwnd = h as isize as HWND;
    let mut name = [0u16; 40];
    // SAFETY: a number that is no window any more is refused by the first call.
    unsafe {
        let n = GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32).max(0) as usize;
        if String::from_utf16_lossy(&name[..n]) == CLASS {
            ShowWindow(hwnd, if IsIconic(hwnd) != 0 { SW_RESTORE } else { SW_SHOW });
            SetForegroundWindow(hwnd);
        }
    }
}
/// Say what went wrong when there is no window to say it in.
pub fn complain(text: &str) {
    // SAFETY: both strings outlive the call.
    unsafe {
        MessageBoxW(null_mut(), wide(text).as_ptr(), wide(TITLE).as_ptr(), MB_ICONERROR);
    }
}
/// Show the window until it is closed.
pub fn run() -> Result<()> {
    files::folder(HOME)?;
    let own = lock("window.lock")?;
    ensure!(own.try_lock().is_ok(), "The recorder window is already open");
    let device = files::read(place("window.json")).ok().and_then(|v| v["device"].as_str().map(str::to_owned));
    let window = Window::new()?;
    let (tell, news) = channel();
    let mut app = App {
        window,
        since: now(),
        request: 0,
        wish: Wish::default(),
        device,
        inputs: None,
        asked: Instant::now(),
        tell,
        news,
        starting: false,
        closing: false,
        error: None,
        phase: Phase::Looking,
        needle: Needle::default(),
        last: Instant::now(),
    };
    files::write(place("window.json"), &app.memory())?;
    app.ask_inputs();
    if let Some((since, wish)) = super::request() {
        (app.request, app.wish) = (since, wish);
    }
    app.window.fit(app.wish.say.as_deref().unwrap_or(""), true);
    app.tick();
    // SAFETY: the loop ends with the window. Messages are plain values.
    unsafe {
        ShowWindow(app.window.hwnd, SW_SHOWNORMAL);
        let mut m = MSG::default();
        while GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
            if m.hwnd == app.window.hwnd && m.message == ACTION {
                match m.wParam {
                    PRESS => app.press(),
                    MENU => app.menu(),
                    RESIZE => app.window.fit(app.wish.say.as_deref().unwrap_or(""), false),
                    CLOSE => app.closing = true,
                    _ => {}
                }
                app.tick();
            } else if m.hwnd == app.window.hwnd && m.message == WM_TIMER {
                app.tick();
            } else if IsDialogMessageW(app.window.hwnd, &m) == 0 {
                TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
    }
    let _ = std::fs::remove_file(place("request.json"));
    Ok(())
}

pub fn visible() -> bool {
    let Some(h) = files::read(place("window.json")).ok().and_then(|v| v["window"].as_i64()) else { return false };
    let hwnd = h as isize as HWND;
    let mut name = [0u16; 40];
    // SAFETY: user32 checks the handle and the supplied buffer length.
    unsafe {
        let n = GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32).max(0) as usize;
        String::from_utf16_lossy(&name[..n]) == CLASS && IsWindowVisible(hwnd) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// The real window drawn off the screen, where nobody sees or clicks it.
    /// Set SOUNDCLI_PICTURES to a folder to look at the results.
    #[test]
    fn the_window_fits_its_words() -> Result<()> {
        let w = Window::new()?;
        let words = "Morgen kommt über den Hafen\nund niemand ist wach außer dir\n\n朝が港を越えてやってくる\nУтро приходит над гаванью";
        w.fit(words, false);
        let mut v = View {
            phase: Phase::Recording,
            seconds: 83.4,
            peak: -9.,
            hold: -6.,
            pitch: "E4".into(),
            line: "Saving to verse.wav".into(),
            words: words.into(),
            ..View::default()
        };
        w.show(&v);
        let height = |s: &Screen| s.back.as_ref().unwrap().size.1;
        let tall = SCREEN.with_borrow(height);
        if let Some(d) = std::env::var_os("SOUNDCLI_PICTURES") {
            SCREEN.with_borrow_mut(|s| {
                let b = s.back.as_mut().unwrap();
                let (w, h) = b.size;
                let raw: Vec<u8> = b.pixels().as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0]]).collect();
                image::RgbImage::from_raw(w as u32, h as u32, raw).unwrap().save(std::path::Path::new(&d).join("window.png")).unwrap();
            });
        }
        // Smaller text rather than a broken line.
        let size = |text: &str| {
            w.fit(text, false);
            SCREEN.with_borrow(|s| s.words)
        };
        let (high, line) = size("Morning comes in");
        assert_eq!((size("Morning comes in\nover the harbour").1, line), (19, 19));
        let long = size("Morning comes in over the harbour, slow");
        assert!(long.1 < line && long.0 < high, "{long:?}");
        // A whole book of words is cut, the window still fits the screen.
        w.fit(&"a line of words\n".repeat(400), false);
        SCREEN.with_borrow(|s| assert!(s.words.1 == 13 && s.words.0 > 100, "{:?}", s.words));
        v.words.clear();
        w.fit("", false);
        w.show(&v);
        SCREEN.with_borrow(|s| assert!(height(s) == s.px(panel::HEIGHT) && height(s) < tall));
        // SAFETY: the window was made above and is ours.
        unsafe {
            assert!(!icon(32).is_null());
            assert!(IsWindowVisible(w.hwnd) == 0);
            DestroyWindow(w.hwnd);
        }
        Ok(())
    }
}
