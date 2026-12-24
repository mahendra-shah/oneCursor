//! Phones, tablets and PCs that can send their screen to a wireless display (Miracast):
//! this PC is that display. Uses Windows' own receiver; needs a Wi-Fi adapter with
//! Wi-Fi Direct, and nothing on the device.

use super::{Feed, State, video::Frame};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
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

#[derive(Default)]
struct Shared {
    /// The window waiting for a device, or showing one.
    feed: Mutex<Option<Arc<Feed>>>,
    now: Mutex<Option<(MiracastReceiverConnection, Option<Player>)>>,
}

impl Shared {
    fn feed(&self) -> Option<Arc<Feed>> {
        self.feed.lock().ok()?.clone().filter(|f| !f.closed())
    }

    /// The device is gone: clear up, and tell the window once.
    fn left(&self, how: &str) {
        let had = self.now.lock().is_ok_and(|n| n.is_some());
        self.drop_link();
        if let Some(f) = self.feed()
            && had
        {
            f.log(format!("wireless display: the device left ({how})"));
            f.state(State::Ended);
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

/// The receiver, on a thread of its own (its calls take their time). Listens while it lives.
pub struct Cast {
    shared: Arc<Shared>,
    stop: Option<Sender<()>>,
}

impl Cast {
    pub fn start(feed: Arc<Feed>) -> Cast {
        let shared = Arc::new(Shared { feed: Mutex::new(Some(feed.clone())), ..Default::default() });
        let (tx, rx) = channel::<()>();
        let s = shared.clone();
        let _ = std::thread::Builder::new().name("oneCursor wireless display".into()).spawn(move || {
            unsafe {
                let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
            }
            match listen(&s) {
                Ok(l) => {
                    feed.log("wireless display: listening".into());
                    if let Some(f) = s.feed() {
                        f.state(State::Waiting);
                    }
                    // Until `Cast` is dropped.
                    let _ = rx.recv();
                    s.drop_link();
                    let _ = l.Close();
                    feed.log("wireless display: stopped".into());
                }
                Err(why) => {
                    feed.log(format!("wireless display: {why}"));
                    if let Some(f) = s.feed() {
                        f.state(State::Failed(why));
                    }
                }
            }
        });
        Cast { shared, stop: Some(tx) }
    }
}

impl Drop for Cast {
    fn drop(&mut self) {
        if let Ok(mut f) = self.shared.feed.lock() {
            f.take();
        }
        self.stop.take();
    }
}

const NO_WIFI: &str = "This PC can't be a wireless display. It needs Wi-Fi, switched on, with an adapter that supports Miracast.";

fn listen(shared: &Arc<Shared>) -> std::result::Result<MiracastReceiverSession, String> {
    let odd = |e: windows::core::Error| format!("Windows didn't start its wireless display ({}).", e.message());
    let r = MiracastReceiver::new().map_err(|_| NO_WIFI.to_string())?;
    if let Ok(w) = r.GetStatus().and_then(|s| s.WiFiStatus())
        && matches!(w, MiracastReceiverWiFiStatus::MiracastNotSupported | MiracastReceiverWiFiStatus::MiracastSupportNotOptimized)
        && w == MiracastReceiverWiFiStatus::MiracastNotSupported
    {
        return Err(NO_WIFI.into());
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
        let Some(f) = s.feed() else {
            return c.Disconnect(MiracastReceiverDisconnectReason::DisconnectedByUser);
        };
        let name = c.Transmitter().and_then(|t| t.Name()).map(|n| n.to_string()).unwrap_or_default();
        let pin = a.Pin().map(|p| p.to_string()).unwrap_or_default();
        f.log("wireless display: a device is connecting".into());
        f.state(if pin.is_empty() { State::Connecting } else { State::Pin { name, pin } });
        s.drop_link();
        if let Ok(mut n) = s.now.lock() {
            *n = Some((c, None));
        }
        Ok(())
    }))
    .map_err(odd)?;
    let s = shared.clone();
    l.MediaSourceCreated(&TypedEventHandler::new(move |_, a: Ref<MiracastReceiverMediaSourceCreatedEventArgs>| {
        let a = a.ok()?;
        let Some(f) = s.feed() else { return Ok(()) };
        // A polite goodbye only ends the picture; a lost link is `Disconnected`. (Not on
        // the player's own thread: the player goes away with it.)
        let over = s.clone();
        let ended = move || {
            let over = over.clone();
            let _ = std::thread::Builder::new().name("oneCursor wireless display".into()).spawn(move || over.left("ended"));
        };
        match Player::new(&a.MediaSource()?.cast()?, f.clone(), ended) {
            Ok(p) => {
                if let Ok(mut n) = s.now.lock()
                    && let Some(n) = n.as_mut()
                {
                    n.1 = Some(p);
                }
            }
            Err(e) => {
                f.log(format!("wireless display: no player: {e}"));
                f.state(State::Failed("Windows can't play the picture that arrives. “N” editions of Windows need the Media Feature Pack for it.".into()));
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
    pub(super) fn new(source: &IMediaPlaybackSource, feed: Arc<Feed>, ended: impl Fn() + Send + 'static) -> Result<Player> {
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
            f.log(format!("wireless display: playing failed: {:?}", a.ok()?.ExtendedErrorCode()));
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
