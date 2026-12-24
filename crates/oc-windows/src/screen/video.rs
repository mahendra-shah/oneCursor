//! Pictures from another device's screen: H.264 (Windows' own decoder) and JPEG, turned
//! into BGRA for the viewer.

use std::sync::OnceLock;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{Error, GUID, HRESULT, Interface, PCSTR, Result, s, w};

/// One picture: BGRA, rows of `w * 4` bytes, top first.
#[derive(Default)]
pub struct Frame {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

/// The few Media Foundation functions used, found when first needed: "N" editions of
/// Windows come without them, and oneCursor must start there all the same.
struct Mf {
    media_type: unsafe extern "system" fn(*mut *mut core::ffi::c_void) -> HRESULT,
    sample: unsafe extern "system" fn(*mut *mut core::ffi::c_void) -> HRESULT,
    buffer: unsafe extern "system" fn(u32, *mut *mut core::ffi::c_void) -> HRESULT,
}

fn mf() -> Result<&'static Mf> {
    static MF: OnceLock<Option<Mf>> = OnceLock::new();
    MF.get_or_init(|| unsafe {
        let lib = LoadLibraryW(w!("mfplat.dll")).ok()?;
        let get = |n: PCSTR| GetProcAddress(lib, n);
        // The signatures are those of mfapi.h.
        #[allow(clippy::missing_transmute_annotations)]
        let (startup, mf) = {
            let startup: unsafe extern "system" fn(u32, u32) -> HRESULT = std::mem::transmute(get(s!("MFStartup"))?);
            let mf = Mf {
                media_type: std::mem::transmute(get(s!("MFCreateMediaType"))?),
                sample: std::mem::transmute(get(s!("MFCreateSample"))?),
                buffer: std::mem::transmute(get(s!("MFCreateMemoryBuffer"))?),
            };
            (startup, mf)
        };
        startup(MF_VERSION, MFSTARTUP_LITE).is_ok().then_some(mf)
    })
    .as_ref()
    .ok_or_else(|| Error::from(MF_E_TOPO_CODEC_NOT_FOUND))
}

fn made<T: Interface>(f: impl FnOnce(*mut *mut core::ffi::c_void) -> HRESULT) -> Result<T> {
    let mut p = std::ptr::null_mut();
    f(&mut p).ok()?;
    if p.is_null() { Err(Error::from(windows::Win32::Foundation::E_POINTER)) } else { Ok(unsafe { T::from_raw(p) }) }
}

fn sample(cap: u32) -> Result<(IMFSample, IMFMediaBuffer)> {
    let m = mf()?;
    let s: IMFSample = made(|p| unsafe { (m.sample)(p) })?;
    let b: IMFMediaBuffer = made(|p| unsafe { (m.buffer)(cap.max(1), p) })?;
    unsafe { s.AddBuffer(&b)? };
    Ok((s, b))
}

const LOW_LATENCY: GUID = GUID::from_u128(0x9c27891a_ed7a_40e1_88e8_b22727a024ee);

#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Shape {
    stride: usize,
    /// Rows of brightness stored (the colour rows follow them).
    rows: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    /// BT.601 colours (small, old-style pictures) rather than BT.709.
    bt601: bool,
    full: bool,
}

/// H.264 as it comes from a browser's encoder: Annex B, one picture per chunk.
pub struct H264 {
    t: IMFTransform,
    shape: Option<Shape>,
    out: u32,
    time: i64,
}

impl H264 {
    pub fn new() -> Result<H264> {
        let m = mf()?;
        unsafe {
            let t: IMFTransform = CoCreateInstance(&CMSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
            if let Ok(a) = t.GetAttributes() {
                // Pictures as they come, none held back.
                let _ = a.SetUINT32(&LOW_LATENCY, 1);
            }
            let ty: IMFMediaType = made(|p| (m.media_type)(p))?;
            ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            ty.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            ty.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_MixedInterlaceOrProgressive.0 as u32)?;
            t.SetInputType(0, &ty, 0)?;
            let mut d = H264 { t, shape: None, out: 0, time: 0 };
            d.output_type()?;
            d.t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            d.t.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(d)
        }
    }

    fn output_type(&mut self) -> Result<()> {
        unsafe {
            for i in 0.. {
                let ty = self.t.GetOutputAvailableType(0, i)?;
                if ty.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_NV12 {
                    continue;
                }
                self.t.SetOutputType(0, &ty, 0)?;
                let size = ty.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                let (cw, ch) = ((size >> 32) as usize, (size & 0xffff_ffff) as usize);
                let mut a = MFVideoArea::default();
                let bytes = std::slice::from_raw_parts_mut(&mut a as *mut _ as *mut u8, std::mem::size_of::<MFVideoArea>());
                let (mut x, mut y, mut w, mut h) = (0, 0, cw, ch);
                if ty.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, None).is_ok() && a.Area.cx > 0 && a.Area.cy > 0 {
                    (x, y) = (a.OffsetX.value.max(0) as usize & !1, a.OffsetY.value.max(0) as usize & !1);
                    (w, h) = ((a.Area.cx as usize).min(cw.saturating_sub(x)), (a.Area.cy as usize).min(ch.saturating_sub(y)));
                }
                let stride = ty.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(cw, |s| (s as i32).unsigned_abs() as usize).max(cw);
                let bt601 = match ty.GetUINT32(&MF_MT_YUV_MATRIX) {
                    Ok(m) if m == MFVideoTransferMatrix_BT601.0 as u32 => true,
                    Ok(m) if m == MFVideoTransferMatrix_BT709.0 as u32 => false,
                    _ => ch < 720,
                };
                let full = ty.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).is_ok_and(|r| r == MFNominalRange_0_255.0 as u32);
                self.shape = (w > 0 && h > 0).then_some(Shape { stride, rows: ch, x, y, w, h, bt601, full });
                self.out = self.t.GetOutputStreamInfo(0)?.cbSize;
                return Ok(());
            }
            Err(Error::from(MF_E_INVALIDMEDIATYPE))
        }
    }

    /// Decode one chunk; the newest finished picture, if any.
    pub fn decode(&mut self, data: &[u8], spare: &mut Vec<u8>) -> Result<Option<Frame>> {
        unsafe {
            let (s, b) = sample(data.len() as u32)?;
            let mut p = std::ptr::null_mut();
            b.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            b.Unlock()?;
            b.SetCurrentLength(data.len() as u32)?;
            s.SetSampleTime(self.time)?;
            s.SetSampleDuration(333_333)?;
            self.time += 333_333;
            let mut got = None;
            for _ in 0..4 {
                match self.t.ProcessInput(0, &s, 0) {
                    Err(e) if e.code() == MF_E_NOTACCEPTING => got = self.pull(spare)?.or(got),
                    r => {
                        r?;
                        break;
                    }
                }
            }
            Ok(self.pull(spare)?.or(got))
        }
    }

    fn pull(&mut self, spare: &mut Vec<u8>) -> Result<Option<Frame>> {
        let mut got = None;
        loop {
            let (s, b) = sample(self.out)?;
            let mut o = [MFT_OUTPUT_DATA_BUFFER { pSample: std::mem::ManuallyDrop::new(Some(s)), ..Default::default() }];
            let mut status = 0;
            let r = unsafe { self.t.ProcessOutput(0, &mut o, &mut status) };
            let [mut o] = o;
            unsafe {
                std::mem::ManuallyDrop::drop(&mut o.pSample);
                std::mem::ManuallyDrop::drop(&mut o.pEvents);
            }
            match r {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(got),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.output_type()?;
                    continue;
                }
                Err(e) => return Err(e),
            }
            let Some(sh) = self.shape else { continue };
            unsafe {
                let (mut p, mut n) = (std::ptr::null_mut(), 0);
                b.Lock(&mut p, None, Some(&mut n))?;
                let data = std::slice::from_raw_parts(p, n as usize);
                if data.len() >= sh.stride * sh.rows * 3 / 2 {
                    let mut px = got.take().map_or_else(|| std::mem::take(spare), |f: Frame| f.px);
                    nv12_to_bgra(data, &sh, &mut px);
                    got = Some(Frame { w: sh.w as u32, h: sh.h as u32, px });
                }
                b.Unlock()?;
            }
        }
    }
}

fn nv12_to_bgra(src: &[u8], s: &Shape, out: &mut Vec<u8>) {
    out.resize(s.w * s.h * 4, 255);
    // Fixed point, 13 bits.
    let (yo, yk) = if s.full { (0, 8192) } else { (16, 9539) };
    let (rv, gu, gv, bu) = match (s.bt601, s.full) {
        (true, false) => (13075, 3209, 6660, 16525),
        (true, true) => (11485, 2819, 5850, 14516),
        (false, false) => (14686, 1747, 4366, 17305),
        (false, true) => (12901, 1535, 3835, 15201),
    };
    let rows = |first: usize, part: &mut [u8]| {
        for (i, row) in part.chunks_exact_mut(s.w * 4).enumerate() {
            let y = s.y + first + i;
            let ys = &src[y * s.stride + s.x..][..s.w];
            let cs = &src[(s.rows + y / 2) * s.stride + s.x..];
            let cs = &cs[..((s.w + 1) & !1).min(cs.len())];
            for ((px, yy), c) in row.as_chunks_mut::<8>().0.iter_mut().zip(ys.as_chunks::<2>().0).zip(cs.as_chunks::<2>().0) {
                let (u, v) = (c[0] as i32 - 128, c[1] as i32 - 128);
                let (dr, dg, db) = (rv * v, gu * u + gv * v, bu * u);
                for k in 0..2 {
                    let l = (yy[k] as i32 - yo) * yk + 4096;
                    px[k * 4] = ((l + db) >> 13).clamp(0, 255) as u8;
                    px[k * 4 + 1] = ((l - dg) >> 13).clamp(0, 255) as u8;
                    px[k * 4 + 2] = ((l + dr) >> 13).clamp(0, 255) as u8;
                    px[k * 4 + 3] = 255;
                }
            }
            if s.w % 2 == 1 {
                let l = (((ys[s.w - 1] as i32 - yo) * yk + 4096) >> 13).clamp(0, 255) as u8;
                row[(s.w - 1) * 4..].copy_from_slice(&[l, l, l, 255]);
            }
        }
    };
    // Large pictures in two halves at once.
    if s.h >= 700 {
        let half = s.h / 2;
        let (a, b) = out.split_at_mut(half * s.w * 4);
        std::thread::scope(|t| {
            t.spawn(|| rows(half, b));
            rows(0, a);
        });
    } else {
        rows(0, out);
    }
}

/// A JPEG picture (browsers without a usable H.264 encoder, or a PC without the decoder).
pub fn jpeg(data: &[u8], spare: &mut Vec<u8>) -> Result<Frame> {
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let st = f.CreateStream()?;
        st.InitializeFromMemory(data)?;
        let d = f.CreateDecoderFromStream(&st, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
        let c = f.CreateFormatConverter()?;
        c.Initialize(&d.GetFrame(0)?, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let (mut w, mut h) = (0, 0);
        c.GetSize(&mut w, &mut h)?;
        if w == 0 || h == 0 || w > 8192 || h > 8192 {
            return Err(Error::from(windows::Win32::Foundation::E_INVALIDARG));
        }
        let mut px = std::mem::take(spare);
        px.resize((w * h * 4) as usize, 255);
        c.CopyPixels(std::ptr::null(), w * 4, &mut px)?;
        Ok(Frame { w, h, px })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_survive_the_way_from_yuv() {
        // White, black, and BT.709 red, two by two pixels each.
        for (y, u, v, want) in [(235u8, 128u8, 128u8, [255, 255, 255]), (16, 128, 128, [0, 0, 0]), (63, 102, 240, [0, 0, 255])] {
            let src = [y, y, 9, 9, y, y, 9, 9, u, v, 9, 9];
            let mut out = Vec::new();
            nv12_to_bgra(&src, &Shape { stride: 4, rows: 2, x: 0, y: 0, w: 2, h: 2, bt601: false, full: false }, &mut out);
            assert_eq!(out.len(), 16);
            for p in out.as_chunks::<4>().0 {
                for k in 0..3 {
                    assert!((p[k] as i32 - want[k]).abs() <= 3, "{y},{u},{v}: {p:?}");
                }
            }
        }
    }

    #[test]
    fn nonsense_is_not_a_picture() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        assert!(jpeg(b"not a picture", &mut Vec::new()).is_err());
        if let Ok(mut d) = H264::new() {
            assert!(!matches!(d.decode(&[0, 0, 0, 1, 0x65, 1, 2, 3], &mut Vec::new()), Ok(Some(_))));
        }
    }
}
