//! Phones, tablets and PCs that can send their screen to a wireless display (Miracast):
//! this PC is that display. Uses Windows' own receiver; needs a Wi-Fi adapter with
//! Wi-Fi Direct, and nothing on the device.
//!
//! Windows lets a process be a wireless display once: after its first session no other
//! gets a device. So the receiver is a process of its own, this same program started with
//! [`CAST_ARG`], and lives as long as the window that shows the picture. Pictures and news
//! come over its output; when its input closes (also because oneCursor is gone) it ends.

use super::{Feed, State, video::Frame};
use std::io::{BufReader, Read, Write};
use std::os::windows::process::CommandExt;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::ApplicationModel::Core::CoreApplicationView;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::DirectX::Direct3D11::IDirect3DSurface;
use windows::Media::Miracast::*;
use windows::Media::Playback::{IMediaPlaybackSource, MediaPlayer, MediaPlayerFailedEventArgs};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGISurface;
use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11SurfaceFromDXGISurface;
use windows::core::{IInspectable, Interface, Ref, Result};

struct Shared {
    out: Arc<dyn Out>,
    now: Mutex<Option<(MiracastReceiverConnection, Option<Player>)>>,
}

impl Shared {
    /// The device is gone: clear up, and tell the window once.
    fn left(&self, how: &str) {
        let had = self.now.lock().is_ok_and(|n| n.is_some());
        self.drop_link();
        if had {
            self.out.log(format!("the device left ({how})"));
            self.out.state(State::Ended);
        }
    }

    fn drop_link(&self) {
        let l = self.now.lock().ok().and_then(|mut n| n.take());
        if let Some((c, p)) = l {
            drop(p);
            let _ = c.Disconnect(MiracastReceiverDisconnectReason::Finished);
            let _ = c.Close();
        }
    }
}

/// The first argument that makes this program the receiver.
pub const CAST_ARG: &str = "--wireless-display";

// What the receiver says: one of these, the length of what follows (u32), and that.
const LOG: u8 = b'l';
const PICTURE: u8 = b'p';
const WAITING: u8 = b'w';
const CONNECTING: u8 = b'c';
const PIN: u8 = b'n';
const ENDED: u8 = b'e';
const FAILED: u8 = b'f';

/// Where the receiver's pictures and news go.
pub(super) trait Out: Send + Sync {
    fn frame(&self, f: Frame);
    fn state(&self, s: State);
    fn log(&self, s: String);
    /// A picture's memory, used again.
    fn spare(&self) -> Vec<u8>;
}

/// To the oneCursor that started this process.
#[derive(Default)]
struct Pipe {
    out: Mutex<()>,
    spare: Mutex<Vec<u8>>,
}

impl Pipe {
    fn say(&self, kind: u8, parts: &[&[u8]]) {
        let Ok(_one) = self.out.lock() else { return };
        let mut o = std::io::stdout().lock();
        let n = parts.iter().map(|p| p.len()).sum::<usize>() as u32;
        let _ = o.write_all(&[&[kind][..], &n.to_le_bytes()].concat());
        for p in parts {
            let _ = o.write_all(p);
        }
        let _ = o.flush();
    }
}

impl Out for Pipe {
    fn frame(&self, f: Frame) {
        self.say(PICTURE, &[&f.w.to_le_bytes(), &f.h.to_le_bytes(), &f.px]);
        if let Ok(mut s) = self.spare.lock() {
            *s = f.px;
        }
    }

    fn state(&self, s: State) {
        match s {
            State::Waiting => self.say(WAITING, &[]),
            State::Connecting => self.say(CONNECTING, &[]),
            State::Pin { name, pin } => self.say(PIN, &[pin.as_bytes(), b"\n", name.as_bytes()]),
            State::Ended => self.say(ENDED, &[]),
            State::Failed(why) => self.say(FAILED, &[why.as_bytes()]),
            State::Starting | State::Live => {}
        }
    }

    fn log(&self, s: String) {
        self.say(LOG, &[s.as_bytes()]);
    }

    fn spare(&self) -> Vec<u8> {
        self.spare.lock().map(|mut s| std::mem::take(&mut *s)).unwrap_or_default()
    }
}

/// The receiver's process: a wireless display until its input closes.
pub fn receiver() {
    unsafe {
        let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
    }
    let shared = Arc::new(Shared { out: Arc::new(Pipe::default()), now: Mutex::new(None) });
    let l = listen(&shared);
    match &l {
        Ok(_) => {
            shared.out.log("listening".into());
            // A quick device may be here already.
            if let Ok(n) = shared.now.lock()
                && n.is_none()
            {
                shared.out.state(State::Waiting);
            }
        }
        Err(why) => {
            shared.out.log(why.clone());
            shared.out.state(State::Failed(why.clone()));
        }
    }
    let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
    // Say goodbye to the device, but never stay for it.
    let _ = std::thread::Builder::new().spawn(|| {
        std::thread::sleep(Duration::from_secs(2));
        std::process::exit(0);
    });
    shared.drop_link();
    if let Ok(l) = l {
        let _ = l.Close();
    }
    std::process::exit(0);
}

/// The receiver as the window has it. Listens while this lives.
pub struct Cast {
    /// Closing it ends the receiver.
    stop: Arc<Mutex<Option<ChildStdin>>>,
    gone: Arc<AtomicBool>,
}

impl Cast {
    pub(super) fn start(feed: Arc<Feed>) -> Cast {
        let (stop, gone) = (Arc::new(Mutex::new(None)), Arc::new(AtomicBool::new(false)));
        let (st, go) = (stop.clone(), gone.clone());
        let _ = std::thread::Builder::new().name("oneCursor wireless display".into()).spawn(move || {
            // The one before must have let go of Windows' receiver.
            static ONE: Mutex<()> = Mutex::new(());
            let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
            let why = match run(&feed, &st, &go) {
                Ok(()) => "stopped".into(),
                Err(e) => e.to_string(),
            };
            feed.log(format!("wireless display: {why}"));
            if !go.load(SeqCst) && !matches!(feed.now(), State::Failed(_)) {
                feed.state(State::Failed("The wireless display stopped. Try again.".into()));
            }
        });
        Cast { stop, gone }
    }
}

impl Drop for Cast {
    fn drop(&mut self) {
        self.gone.store(true, SeqCst);
        if let Ok(mut s) = self.stop.lock() {
            s.take();
        }
    }
}

/// Start the receiver and pass on what it says, until it ends.
fn run(feed: &Feed, stop: &Mutex<Option<ChildStdin>>, gone: &AtomicBool) -> std::io::Result<()> {
    if gone.load(SeqCst) {
        return Ok(());
    }
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut c = Command::new(std::env::current_exe()?).arg(CAST_ARG).creation_flags(CREATE_NO_WINDOW).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    if let Ok(mut s) = stop.lock() {
        *s = c.stdin.take();
        // Closed while it started.
        if gone.load(SeqCst) {
            s.take();
        }
    }
    if let Some(o) = c.stdout.take() {
        listen_to(feed, BufReader::with_capacity(1 << 16, o));
    }
    if let Ok(mut s) = stop.lock() {
        s.take();
    }
    c.wait().map(|_| ())
}

fn listen_to(feed: &Feed, mut o: impl Read) {
    let mut head = [0u8; 5];
    while o.read_exact(&mut head).is_ok() {
        let n = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
        if head[0] == PICTURE {
            let mut size = [0u8; 8];
            let mut px = feed.spare();
            if n < 8 || o.read_exact(&mut size).is_err() {
                return;
            }
            px.resize(n - 8, 0);
            if o.read_exact(&mut px).is_err() {
                return;
            }
            let (w, h) = (u32::from_le_bytes([size[0], size[1], size[2], size[3]]), u32::from_le_bytes([size[4], size[5], size[6], size[7]]));
            if w as usize * h as usize * 4 != px.len() {
                return;
            }
            feed.frame(Frame { w, h, px });
            continue;
        }
        let mut text = vec![0u8; n];
        if o.read_exact(&mut text).is_err() {
            return;
        }
        let text = String::from_utf8_lossy(&text).into_owned();
        match head[0] {
            LOG => feed.log(format!("wireless display: {text}")),
            WAITING => feed.state(State::Waiting),
            CONNECTING => feed.state(State::Connecting),
            PIN => {
                let (pin, name) = text.split_once('\n').unwrap_or((&text, ""));
                feed.state(State::Pin { name: name.into(), pin: pin.into() });
            }
            ENDED => feed.state(State::Ended),
            FAILED => feed.state(State::Failed(text)),
            _ => return,
        }
    }
}

const NO_WIFI: &str = "This PC can't be a wireless display. It needs Wi-Fi, switched on, with an adapter that supports Miracast.";

fn listen(shared: &Arc<Shared>) -> std::result::Result<MiracastReceiverSession, String> {
    let odd = |e: windows::core::Error| format!("Windows didn't start its wireless display ({}).", e.message());
    let r = MiracastReceiver::new().map_err(|_| NO_WIFI.to_string())?;
    if let Ok(w) = r.GetStatus().and_then(|s| s.WiFiStatus()) {
        shared.out.log(format!(
            "this PC's Wi-Fi: {}",
            match w {
                MiracastReceiverWiFiStatus::MiracastSupported => "suitable",
                MiracastReceiverWiFiStatus::MiracastSupportNotOptimized => "suitable, but not the best",
                MiracastReceiverWiFiStatus::MiracastNotSupported => "can't do it",
                _ => "Windows doesn't say",
            }
        ));
        if w == MiracastReceiverWiFiStatus::MiracastNotSupported {
            return Err(NO_WIFI.into());
        }
    }
    // No window of the kind Store apps have: Windows takes "none" once the events below
    // have handlers.
    let l = r.CreateSession(None::<&CoreApplicationView>).map_err(odd)?;
    let _ = l.SetAllowConnectionTakeover(false);
    let _ = l.SetMaxSimultaneousConnections(1);
    let s = shared.clone();
    l.ConnectionCreated(&TypedEventHandler::new(move |_, a: Ref<MiracastReceiverConnectionCreatedEventArgs>| {
        let a = a.ok()?;
        let c = a.Connection()?;
        let name = c.Transmitter().and_then(|t| t.Name()).map(|n| n.to_string()).unwrap_or_default();
        let pin = a.Pin().map(|p| p.to_string()).unwrap_or_default();
        s.out.log("a device is connecting".into());
        s.drop_link();
        if let Ok(mut n) = s.now.lock() {
            *n = Some((c, None));
        }
        s.out.state(if pin.is_empty() { State::Connecting } else { State::Pin { name, pin } });
        Ok(())
    }))
    .map_err(odd)?;
    let s = shared.clone();
    l.MediaSourceCreated(&TypedEventHandler::new(move |_, a: Ref<MiracastReceiverMediaSourceCreatedEventArgs>| {
        let a = a.ok()?;
        // A polite goodbye only ends the picture; a lost link is `Disconnected`. (Not on
        // the player's own thread: the player goes away with it.)
        let over = s.clone();
        let ended = move || {
            let over = over.clone();
            let _ = std::thread::Builder::new().name("oneCursor wireless display".into()).spawn(move || over.left("ended"));
        };
        match Player::new(&a.MediaSource()?.cast()?, s.out.clone(), ended) {
            Ok(p) => {
                if let Ok(mut n) = s.now.lock()
                    && let Some(n) = n.as_mut()
                {
                    n.1 = Some(p);
                }
            }
            Err(e) => {
                s.out.log(format!("no player: {e}"));
                s.out.state(State::Failed("Windows can't play the picture that arrives. “N” editions of Windows need the Media Feature Pack for it.".into()));
            }
        }
        Ok(())
    }))
    .map_err(odd)?;
    let s = shared.clone();
    l.Disconnected(&TypedEventHandler::new(move |_, _: Ref<MiracastReceiverDisconnectedEventArgs>| {
        s.left("told");
        Ok(())
    }))
    .map_err(odd)?;
    let st = l.Start().map_err(odd)?;
    match st.Status() {
        Ok(MiracastReceiverSessionStartStatus::Success) => Ok(l),
        Ok(MiracastReceiverSessionStartStatus::MiracastNotSupported) => Err(NO_WIFI.into()),
        Ok(MiracastReceiverSessionStartStatus::AccessDenied) => Err("Windows (or whoever manages this PC) doesn't allow it to be a wireless display.".into()),
        _ => Err(format!("Windows didn't start its wireless display ({}). Another program may be using it.", st.ExtendedError().map_or(0, |e| e.0 as u32))),
    }
}

/// Plays a media source into a [`Feed`], sound included.
pub(super) struct Player {
    player: MediaPlayer,
    over: Arc<AtomicBool>,
}

impl Player {
    pub(super) fn new(source: &IMediaPlaybackSource, feed: Arc<dyn Out>, ended: impl Fn() + Send + 'static) -> Result<Player> {
        let player = MediaPlayer::new()?;
        player.SetRealTimePlayback(true)?;
        player.SetIsVideoFrameServerEnabled(true)?;
        player.SetAutoPlay(true)?;
        // Media keys on this PC are not for it.
        let _ = player.CommandManager().and_then(|c| c.SetIsEnabled(false));
        let grab = Mutex::new(Grab::new()?);
        let over = Arc::new(AtomicBool::new(false));
        let (f, o) = (feed.clone(), over.clone());
        player.VideoFrameAvailable(&TypedEventHandler::new(move |p: Ref<MediaPlayer>, _: Ref<IInspectable>| {
            // One behind: the next one will do.
            if let Ok(mut g) = grab.try_lock()
                && !o.load(SeqCst)
            {
                let mut spare = f.spare();
                if g.take(p.ok()?, &mut spare)? {
                    f.frame(Frame { w: g.w, h: g.h, px: spare });
                }
            }
            Ok(())
        }))?;
        let f = feed;
        player.MediaFailed(&TypedEventHandler::new(move |_, a: Ref<MediaPlayerFailedEventArgs>| {
            f.log(format!("playing failed: {:?}", a.ok()?.ExtendedErrorCode()));
            f.state(State::Failed("The picture stopped. Connect again from the device.".into()));
            Ok(())
        }))?;
        player.MediaEnded(&TypedEventHandler::new(move |_: Ref<MediaPlayer>, _: Ref<IInspectable>| {
            ended();
            Ok(())
        }))?;
        player.SetSource(source)?;
        Ok(Player { player, over })
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.over.store(true, SeqCst);
        let _ = self.player.Pause();
        let _ = self.player.Close();
    }
}

/// Copies the player's pictures out of the graphics card.
struct Grab {
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    tex: Option<(ID3D11Texture2D, ID3D11Texture2D, IDirect3DSurface)>,
    w: u32,
    h: u32,
}

// Used by one thread at a time, on a device that is protected for it.
unsafe impl Send for Grab {}

impl Grab {
    fn new() -> Result<Grab> {
        let mut made = Err(windows::core::Error::empty());
        for kind in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
            let (mut dev, mut ctx) = (None, None);
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | if kind == D3D_DRIVER_TYPE_HARDWARE { D3D11_CREATE_DEVICE_VIDEO_SUPPORT } else { D3D11_CREATE_DEVICE_FLAG(0) };
            made = unsafe { D3D11CreateDevice(None, kind, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx)) };
            if let (Ok(()), Some(dev), Some(ctx)) = (&made, dev, ctx) {
                if let Ok(m) = ctx.cast::<ID3D11Multithread>() {
                    unsafe {
                        let _ = m.SetMultithreadProtected(true);
                    }
                }
                return Ok(Grab { dev, ctx, tex: None, w: 0, h: 0 });
            }
        }
        Err(made.err().unwrap_or_else(windows::core::Error::empty))
    }

    fn take(&mut self, p: &MediaPlayer, px: &mut Vec<u8>) -> Result<bool> {
        let s = p.PlaybackSession()?;
        let (w, h) = (s.NaturalVideoWidth()?, s.NaturalVideoHeight()?);
        if w == 0 || h == 0 || w > 8192 || h > 8192 {
            return Ok(false);
        }
        if self.tex.is_none() || (w, h) != (self.w, self.h) {
            let mut d = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                ..Default::default()
            };
            unsafe {
                let (mut a, mut b) = (None, None);
                self.dev.CreateTexture2D(&d, None, Some(&mut a))?;
                (d.Usage, d.BindFlags, d.CPUAccessFlags) = (D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32);
                self.dev.CreateTexture2D(&d, None, Some(&mut b))?;
                let (Some(a), Some(b)) = (a, b) else { return Ok(false) };
                let surface = CreateDirect3D11SurfaceFromDXGISurface(&a.cast::<IDXGISurface>()?)?.cast()?;
                self.tex = Some((a, b, surface));
                (self.w, self.h) = (w, h);
            }
        }
        let Some((gpu, cpu, surface)) = &self.tex else { return Ok(false) };
        p.CopyFrameToVideoSurface(surface)?;
        let row = w as usize * 4;
        px.resize(row * h as usize, 0);
        unsafe {
            self.ctx.CopyResource(cpu, gpu);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(cpu, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            for (y, out) in px.chunks_exact_mut(row).enumerate() {
                std::ptr::copy_nonoverlapping((m.pData as *const u8).add(y * m.RowPitch as usize), out.as_mut_ptr(), row);
            }
            self.ctx.Unmap(cpu, 0);
        }
        Ok(true)
    }
}
