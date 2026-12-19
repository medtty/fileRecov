//! Previews through the codecs Windows ships, so files can be looked at before they
//! are recovered: WIC for HEIC, RAW and other image formats, Windows.Data.Pdf for the
//! first page of a PDF, and Media Foundation for a frame of a video.
//!
//! Nothing here writes anywhere: PDFs and images are decoded from memory, and videos
//! are read straight from the source through a read-only `IStream`.

use frecov::device::{read_tolerant, Source};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use windows::core::{implement, Interface, GUID, HRESULT, HSTRING};
use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
use windows::Storage::Streams::IRandomAccessStream;
use windows::Win32::Foundation::{E_NOTIMPL, STG_E_ACCESSDENIED, S_FALSE, S_OK};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::*;
use windows::Win32::System::WinRT::{CreateRandomAccessStreamOverStream, BSOS_DEFAULT};
use windows::Win32::UI::Shell::SHCreateMemStream;

/// A decoded picture, RGBA, already scaled to fit the preview.
pub(crate) struct Pic {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

fn com() {
    // Each preview runs on its own thread; a second call on a thread is harmless.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn fit(w: u32, h: u32, max: u32) -> (u32, u32) {
    if w <= max && h <= max {
        return (w.max(1), h.max(1));
    }
    let s = max as f64 / w.max(h) as f64;
    (
        ((w as f64 * s).round() as u32).max(1),
        ((h as f64 * s).round() as u32).max(1),
    )
}

/// Decode an image with whatever WIC codecs are installed (HEIC/HEIF, AVIF, camera RAW
/// with the Raw Image Extension, JPEG XR, ICO, DDS...). Returns the picture and the
/// full-size dimensions.
pub(crate) fn wic_decode(bytes: &[u8], max: u32) -> Result<(Pic, [u32; 2]), String> {
    com();
    unsafe {
        let f: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| e.message())?;
        let st = SHCreateMemStream(Some(bytes)).ok_or("out of memory")?;
        let dec = f
            .CreateDecoderFromStream(&st, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .map_err(|_| "Windows has no decoder installed for this format".to_string())?;
        let fr = dec.GetFrame(0).map_err(|e| e.message())?;
        let (mut w, mut h) = (0, 0);
        fr.GetSize(&mut w, &mut h).map_err(|e| e.message())?;
        let (tw, th) = fit(w, h, max);
        let sc = f.CreateBitmapScaler().map_err(|e| e.message())?;
        sc.Initialize(&fr, tw, th, WICBitmapInterpolationModeFant)
            .map_err(|e| e.message())?;
        let cv = f.CreateFormatConverter().map_err(|e| e.message())?;
        cv.Initialize(
            &sc,
            &GUID_WICPixelFormat32bppRGBA,
            WICBitmapDitherTypeNone,
            None::<&IWICPalette>,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
        .map_err(|e| e.message())?;
        let mut px = vec![0u8; (tw * th * 4) as usize];
        cv.CopyPixels(std::ptr::null(), tw * 4, &mut px)
            .map_err(|_| "the image data is damaged".to_string())?;
        Ok((Pic { w: tw, h: th, px }, [w, h]))
    }
}

/// Render page 1 of a PDF to PNG bytes, `width` pixels wide. Returns (png, page count).
pub(crate) fn pdf_page(bytes: &[u8], width: u32) -> Result<(Vec<u8>, u32), String> {
    com();
    let r = || -> windows::core::Result<(Vec<u8>, u32)> {
        unsafe {
            let input = SHCreateMemStream(Some(bytes)).ok_or_else(windows::core::Error::empty)?;
            let ras: IRandomAccessStream =
                CreateRandomAccessStreamOverStream(&input, BSOS_DEFAULT)?;
            let doc = PdfDocument::LoadFromStreamAsync(&ras)?.join()?;
            let pages = doc.PageCount()?;
            let page = doc.GetPage(0)?;
            let opts = PdfPageRenderOptions::new()?;
            opts.SetDestinationWidth(width)?;
            let out = SHCreateMemStream(None).ok_or_else(windows::core::Error::empty)?;
            let oras: IRandomAccessStream = CreateRandomAccessStreamOverStream(&out, BSOS_DEFAULT)?;
            page.RenderWithOptionsToStreamAsync(&oras, &opts)?.join()?;
            let mut stat = STATSTG::default();
            out.Stat(&mut stat, STATFLAG_NONAME)?;
            out.Seek(0, STREAM_SEEK_SET, None)?;
            let mut v = vec![0u8; stat.cbSize as usize];
            let mut got = 0u32;
            out.Read(
                v.as_mut_ptr() as *mut c_void,
                v.len() as u32,
                Some(&mut got),
            )
            .ok()?;
            v.truncate(got as usize);
            Ok((v, pages))
        }
    };
    r().map_err(|e| {
        let m = e.message();
        if m.is_empty() {
            "the PDF could not be opened (damaged, incomplete or password-protected)".into()
        } else {
            format!("the PDF could not be opened: {m}")
        }
    })
}

/// Read-only `IStream` over a `Source`, so Media Foundation reads only the parts of a
/// (possibly huge) video it needs, straight from the drive.
#[implement(IStream)]
struct SrcStream {
    src: Arc<dyn Source>,
    pos: AtomicU64,
}

impl ISequentialStream_Impl for SrcStream_Impl {
    fn Read(&self, pv: *mut c_void, cb: u32, pcbread: *mut u32) -> HRESULT {
        let pos = self.pos.load(Ordering::Relaxed);
        let n = (cb as u64).min(self.src.len().saturating_sub(pos)) as usize;
        if n > 0 {
            let buf = unsafe { std::slice::from_raw_parts_mut(pv as *mut u8, n) };
            read_tolerant(&*self.src, pos, buf);
        }
        self.pos.store(pos + n as u64, Ordering::Relaxed);
        if !pcbread.is_null() {
            unsafe { *pcbread = n as u32 };
        }
        if n < cb as usize {
            S_FALSE
        } else {
            S_OK
        }
    }
    fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for SrcStream_Impl {
    fn Seek(&self, mv: i64, origin: STREAM_SEEK, newpos: *mut u64) -> windows::core::Result<()> {
        let base = match origin {
            STREAM_SEEK_SET => 0i64,
            STREAM_SEEK_CUR => self.pos.load(Ordering::Relaxed) as i64,
            _ => self.src.len() as i64,
        };
        let p = (base + mv).max(0) as u64;
        self.pos.store(p, Ordering::Relaxed);
        if !newpos.is_null() {
            unsafe { *newpos = p };
        }
        Ok(())
    }
    fn SetSize(&self, _: u64) -> windows::core::Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }
    fn CopyTo(
        &self,
        _: windows::core::Ref<IStream>,
        _: u64,
        _: *mut u64,
        _: *mut u64,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Commit(&self, _: &STGC) -> windows::core::Result<()> {
        Ok(())
    }
    fn Revert(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Stat(&self, st: *mut STATSTG, _: &STATFLAG) -> windows::core::Result<()> {
        if !st.is_null() {
            unsafe {
                *st = STATSTG {
                    r#type: STGTY_STREAM.0 as u32,
                    cbSize: self.src.len(),
                    ..Default::default()
                };
            }
        }
        Ok(())
    }
    fn Clone(&self) -> windows::core::Result<IStream> {
        Ok(SrcStream {
            src: self.src.clone(),
            pos: AtomicU64::new(self.pos.load(Ordering::Relaxed)),
        }
        .into())
    }
}

struct MfSession;
impl MfSession {
    fn start() -> windows::core::Result<Self> {
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };
        Ok(MfSession)
    }
}
impl Drop for MfSession {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

fn reader(src: Arc<dyn Source>, name: &str, video: bool) -> windows::core::Result<IMFSourceReader> {
    unsafe {
        let st: IStream = SrcStream {
            src,
            pos: AtomicU64::new(0),
        }
        .into();
        let bs = MFCreateMFByteStreamOnStream(&st)?;
        // The file name lets Media Foundation pick the container by extension.
        if let Ok(a) = bs.cast::<IMFAttributes>() {
            let _ = a.SetString(&MF_BYTESTREAM_ORIGIN_NAME, &HSTRING::from(name));
        }
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.ok_or_else(windows::core::Error::empty)?;
        if video {
            attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        }
        MFCreateSourceReaderFromByteStream(&bs, &attrs)
    }
}

fn duration(r: &IMFSourceReader) -> Option<f64> {
    unsafe {
        let v = r
            .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
            .ok()?;
        u64::try_from(&v).ok().map(|t| t as f64 / 1e7)
    }
}

fn mf_err(e: windows::core::Error) -> String {
    match e.code().0 as u32 {
        // MF_E_UNSUPPORTED_BYTESTREAM_TYPE, MF_E_INVALID_FILE_FORMAT, MF_E_INVALID_STREAM_DATA
        0xC00D36C4 | 0xC00D36F0 | 0xC00D36E6 => {
            "Windows cannot read this file as media: its start or index is missing or overwritten"
                .into()
        }
        // MF_E_TOPO_CODEC_NOT_FOUND / MF_E_INVALIDMEDIATYPE
        0xC00D5212 | 0xC00D36B4 => "no decoder installed for this format".into(),
        _ => {
            let m = e.message();
            if m.is_empty() {
                format!("{:#010X}", e.code().0)
            } else {
                m
            }
        }
    }
}

/// Length of an audio or video file in seconds, if Windows can parse it.
pub(crate) fn media_duration(src: Arc<dyn Source>, name: &str) -> Result<Option<f64>, String> {
    com();
    let _mf = MfSession::start().map_err(mf_err)?;
    let r = reader(src, name, false).map_err(mf_err)?;
    Ok(duration(&r))
}

/// Decode one frame of a video, about a tenth of the way in (at most 10 s, so a black
/// first frame is skipped). Returns the frame, its size and the duration in seconds.
pub(crate) fn video_frame(
    src: Arc<dyn Source>,
    name: &str,
    max: u32,
) -> Result<(Pic, [u32; 2], Option<f64>), String> {
    com();
    let _mf = MfSession::start().map_err(mf_err)?;
    let r = reader(src, name, true).map_err(mf_err)?;
    let dur = duration(&r);
    unsafe {
        let vs = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let _ = r.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
        r.SetStreamSelection(vs, true)
            .map_err(|_| "this file has no video track".to_string())?;
        let mt = MFCreateMediaType().map_err(mf_err)?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(mf_err)?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)
            .map_err(mf_err)?;
        r.SetCurrentMediaType(vs, None, &mt).map_err(mf_err)?;
        if let Some(d) = dur.filter(|&d| d > 2.0) {
            let at = (d * 0.1).min(10.0);
            let pv = PROPVARIANT::from((at * 1e7) as i64);
            let _ = r.SetCurrentPosition(&GUID::zeroed(), &pv);
        }
        let mut sample = None;
        for _ in 0..300 {
            let mut flags = 0u32;
            r.ReadSample(vs, 0, None, Some(&mut flags), None, Some(&mut sample))
                .map_err(mf_err)?;
            if sample.is_some() || flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
        }
        let sample =
            sample.ok_or("no frame could be decoded (the video data may be overwritten)")?;
        let cur = r.GetCurrentMediaType(vs).map_err(mf_err)?;
        let fs = cur.GetUINT64(&MF_MT_FRAME_SIZE).map_err(mf_err)?;
        let (w, h) = ((fs >> 32) as u32, fs as u32);
        let (mut aw, mut ah) = (w, h);
        let mut area = MFVideoArea::default();
        let blob = std::slice::from_raw_parts_mut(
            &mut area as *mut MFVideoArea as *mut u8,
            std::mem::size_of::<MFVideoArea>(),
        );
        if cur
            .GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, blob, None)
            .is_ok()
        {
            aw = (area.Area.cx as u32).clamp(1, w);
            ah = (area.Area.cy as u32).clamp(1, h);
        }
        let buf = sample.ConvertToContiguousBuffer().map_err(mf_err)?;
        let mut px = vec![0u8; (aw * ah * 4) as usize];
        let copy = |base: *const u8, pitch: isize, px: &mut [u8]| {
            for y in 0..ah as isize {
                let row = std::slice::from_raw_parts(base.offset(y * pitch), (aw * 4) as usize);
                let o = (y as usize) * (aw as usize) * 4;
                for (d, s) in px[o..o + (aw as usize) * 4]
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(row.as_chunks::<4>().0.iter())
                {
                    // BGRX -> RGBA
                    d.copy_from_slice(&[s[2], s[1], s[0], 255]);
                }
            }
        };
        if let Ok(b2) = buf.cast::<IMF2DBuffer>() {
            let (mut p, mut pitch) = (std::ptr::null_mut(), 0i32);
            b2.Lock2D(&mut p, &mut pitch).map_err(mf_err)?;
            copy(p, pitch as isize, &mut px);
            let _ = b2.Unlock2D();
        } else {
            let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
            buf.Lock(&mut p, None, Some(&mut len)).map_err(mf_err)?;
            if (len as u64) < (w as u64 * 4 * ah as u64) {
                let _ = buf.Unlock();
                return Err("the decoded frame is incomplete".into());
            }
            copy(p, (w * 4) as isize, &mut px);
            let _ = buf.Unlock();
        }
        let img = image::RgbaImage::from_raw(aw, ah, px).ok_or("bad frame size")?;
        let (tw, th) = fit(aw, ah, max);
        let t = image::imageops::thumbnail(&img, tw, th);
        Ok((
            Pic {
                w: tw,
                h: th,
                px: t.into_raw(),
            },
            [aw, ah],
            dur,
        ))
    }
}
