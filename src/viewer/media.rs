use std::{
    cell::OnceCell,
    path::Path,
    sync::{Arc, Mutex, mpsc},
};
use windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Media::{
        Core::MediaSource,
        Playback::{
            MediaPlaybackState, MediaPlayer, MediaPlayerFailedEventArgs, MediaPlayerSurface,
        },
    },
    Storage::StorageFile,
    System::{DispatcherQueue, DispatcherQueueController},
    UI::Composition::{CompositionStretch, Compositor, Desktop::DesktopWindowTarget},
    Win32::{
        Foundation::{E_NOTIMPL, HWND, RPC_E_CHANGED_MODE},
        System::{
            LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
            WinRT::{
                Composition::ICompositorDesktopInterop, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT,
                DispatcherQueueOptions, RO_INIT_MULTITHREADED, RO_INIT_SINGLETHREADED,
                RoInitialize, RoUninitialize,
            },
        },
        UI::WindowsAndMessaging::*,
    },
    core::{HSTRING, Interface, Result, s, w},
};

pub(super) fn supports(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            [
                "wav", "mp3", "m4a", "aac", "flac", "wma", "mp4", "m4v", "mov", "mkv", "avi",
                "wmv", "webm",
            ]
            .iter()
            .any(|known| ext.eq_ignore_ascii_case(known))
        })
}

struct Apartment(bool);

impl Apartment {
    fn new(mode: windows::Win32::System::WinRT::RO_INIT_TYPE) -> Result<Self> {
        match unsafe { RoInitialize(mode) } {
            Ok(()) => Ok(Self(true)),
            Err(error) if error.code() == RPC_E_CHANGED_MODE => Ok(Self(false)),
            Err(error) => Err(error),
        }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                RoUninitialize();
            }
        }
    }
}

pub(super) struct Player {
    video: Option<std::result::Result<Video, String>>,
    loading: Option<mpsc::Receiver<Result<MediaSource>>>,
    opening_until: std::time::Instant,
    player: MediaPlayer,
    failure: Arc<Mutex<Option<String>>>,
    _apartment: Apartment,
}

impl Player {
    pub(super) fn open(path: &Path, ctx: &egui::Context) -> Result<Self> {
        let apartment = Apartment::new(RO_INIT_SINGLETHREADED)?;
        let player = MediaPlayer::new()?;
        player.SetAutoPlay(false)?;
        player.CommandManager()?.SetIsEnabled(false)?;
        let failure = Arc::new(Mutex::new(None));
        let error = failure.clone();
        let repaint = ctx.clone();
        let viewport = ctx.viewport_id();
        player.MediaFailed(
            &TypedEventHandler::<MediaPlayer, MediaPlayerFailedEventArgs>::new(move |_, args| {
                if let Some(args) = args.as_ref() {
                    *error.lock().unwrap() = Some(args.ErrorMessage()?.to_string_lossy());
                    repaint.request_repaint_of(viewport);
                }
                Ok(())
            }),
        )?;
        let path = HSTRING::from(path.as_os_str());
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let result = (|| {
                let _apartment = Apartment::new(RO_INIT_MULTITHREADED)?;
                let file = StorageFile::GetFileFromPathAsync(&path)?.join()?;
                MediaSource::CreateFromStorageFile(&file)
            })();
            let _ = sender.send(result);
            repaint.request_repaint_of(viewport);
        });
        let opening_until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        Ok(Self {
            video: None,
            loading: Some(receiver),
            opening_until,
            player,
            failure,
            _apartment: apartment,
        })
    }

    pub(super) fn toggle(&mut self) -> Result<()> {
        let state = self.player.PlaybackSession()?.PlaybackState()?;
        if state == MediaPlaybackState::Playing {
            self.player.Pause()
        } else {
            self.player.Play()
        }
    }

    fn show_error(&self, error: impl ToString) {
        *self.failure.lock().unwrap() = Some(error.to_string());
    }

    pub(super) fn ui(
        &mut self,
        ui: &mut egui::Ui,
        rect: egui::Rect,
        parent: Option<HWND>,
        visible: bool,
    ) {
        if let Some(receiver) = &self.loading {
            match receiver.try_recv() {
                Ok(result) => {
                    self.loading = None;
                    if let Err(error) = result.and_then(|source| self.player.SetSource(&source)) {
                        self.show_error(error);
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.loading = None;
                    self.show_error("Windows stopped opening the media.");
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let error = self.failure.lock().unwrap().clone();
        let Ok(session) = self.player.PlaybackSession() else {
            return;
        };
        let duration = session
            .NaturalDuration()
            .map_or(0, |time| time.Duration.max(0));
        let state = session.PlaybackState().unwrap_or(MediaPlaybackState::None);
        let video_rect = egui::Rect::from_min_max(rect.min, rect.max - egui::vec2(0.0, 40.0));
        let controls = egui::Rect::from_min_max(egui::pos2(rect.min.x, video_rect.max.y), rect.max);
        if !ui.ctx().will_discard()
            && let Some(parent) = parent
            && session.NaturalVideoWidth().unwrap_or(0) > 0
        {
            let video = self.video.get_or_insert_with(|| {
                Video::new(parent, &self.player).map_err(|error| error.message())
            });
            if let Ok(video) = video {
                video.layout(
                    video_rect,
                    ui.ctx().pixels_per_point(),
                    visible && error.is_none(),
                );
            }
        }
        let can_play = self.loading.is_none() && error.is_none();
        if let Some(error) = error.or_else(|| {
            self.video
                .as_ref()
                .and_then(|video| video.as_ref().err())
                .cloned()
        }) {
            ui.scope_builder(egui::UiBuilder::new().max_rect(video_rect), |ui| {
                ui.centered_and_justified(|ui| ui.label(error));
            });
        }
        ui.scope_builder(
            egui::UiBuilder::new().max_rect(controls.shrink(5.0)),
            |ui| {
                ui.horizontal(|ui| {
                    let label = if state == MediaPlaybackState::Playing {
                        "Pause"
                    } else {
                        "Play"
                    };
                    if ui
                        .add_enabled(
                            can_play,
                            egui::Button::new(label).min_size(egui::vec2(68.0, 24.0)),
                        )
                        .clicked()
                        && let Err(error) = self.toggle()
                    {
                        self.show_error(error);
                    }
                    if can_play && duration > 0 && session.CanSeek().unwrap_or(false) {
                        let mut position = session.Position().map_or(0, |time| time.Duration.max(0))
                            as f64
                            / 10_000_000.0;
                        if ui
                            .add(
                                egui::Slider::new(
                                    &mut position,
                                    0.0..=(duration as f64 / 10_000_000.0),
                                )
                                .show_value(false)
                                .trailing_fill(true)
                                .clamping(egui::SliderClamping::Always),
                            )
                            .changed()
                            && let Err(error) = session.SetPosition(TimeSpan {
                                Duration: (position * 10_000_000.0) as i64,
                            })
                        {
                            self.show_error(error);
                        }
                    } else if self.loading.is_some()
                        || matches!(
                            state,
                            MediaPlaybackState::Opening | MediaPlaybackState::Buffering
                        )
                    {
                        ui.spinner();
                    }
                });
            },
        );
        let opening = duration == 0 && std::time::Instant::now() < self.opening_until;
        if self.loading.is_some()
            || opening
            || matches!(
                state,
                MediaPlaybackState::Opening
                    | MediaPlaybackState::Playing
                    | MediaPlaybackState::Buffering
            )
        {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.player.Pause();
        self.video = None;
        let _ = self.player.Close();
    }
}

struct Video {
    window: usize,
    target: Option<DesktopWindowTarget>,
    _surface: Option<MediaPlayerSurface>,
    area: [i32; 4],
    visible: bool,
}

thread_local! {
    static QUEUE: OnceCell<DispatcherQueueController> = const { OnceCell::new() };
}

fn create_dispatcher_queue() -> Result<DispatcherQueueController> {
    type CreateQueue = unsafe extern "system" fn(
        DispatcherQueueOptions,
        *mut *mut std::ffi::c_void,
    ) -> windows::core::HRESULT;
    static CREATE: std::sync::OnceLock<Option<CreateQueue>> = std::sync::OnceLock::new();
    let create = CREATE
        .get_or_init(|| unsafe {
            let module =
                LoadLibraryExW(w!("CoreMessaging.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let address = GetProcAddress(module, s!("CreateDispatcherQueueController"))?;
            Some(std::mem::transmute::<_, CreateQueue>(address))
        })
        .ok_or_else(|| windows::core::Error::from(E_NOTIMPL))?;
    let options = DispatcherQueueOptions {
        dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
        threadType: DQTYPE_THREAD_CURRENT,
        apartmentType: DQTAT_COM_NONE,
    };
    let mut controller = std::ptr::null_mut();
    unsafe {
        create(options, &mut controller).ok()?;
        if controller.is_null() {
            return Err(E_NOTIMPL.into());
        }
        Ok(DispatcherQueueController::from_raw(controller))
    }
}

impl Video {
    fn new(parent: HWND, player: &MediaPlayer) -> Result<Self> {
        if DispatcherQueue::GetForCurrentThread().is_err() {
            QUEUE.with(|queue| -> Result<()> {
                if queue.get().is_none() {
                    let _ = queue.set(create_dispatcher_queue()?);
                }
                Ok(())
            })?;
        }
        let child = unsafe {
            CreateWindowExW(
                WS_EX_TRANSPARENT,
                w!("STATIC"),
                w!(""),
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                0,
                0,
                Some(parent),
                None,
                None,
                None,
            )
        }?;
        let mut video = Self {
            window: child.0 as usize,
            target: None,
            _surface: None,
            area: [0; 4],
            visible: false,
        };
        let compositor = Compositor::new()?;
        let interop = compositor.cast::<ICompositorDesktopInterop>()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(child, true) }?;
        let surface = player.GetSurface(&compositor)?;
        let brush = compositor.CreateSurfaceBrushWithSurface(&surface.CompositionSurface()?)?;
        brush.SetStretch(CompositionStretch::Uniform)?;
        let visual = compositor.CreateSpriteVisual()?;
        visual.SetRelativeSizeAdjustment(windows_numerics::Vector2 { X: 1.0, Y: 1.0 })?;
        visual.SetBrush(&brush)?;
        target.SetRoot(&visual)?;
        video.target = Some(target);
        video._surface = Some(surface);
        Ok(video)
    }

    fn layout(&mut self, rect: egui::Rect, scale: f32, visible: bool) {
        let area = [rect.left(), rect.top(), rect.width(), rect.height()]
            .map(|value| (value * scale).round() as i32);
        let [x, y, width, height] = area;
        let child = HWND(self.window as _);
        if visible && width > 0 && height > 0 {
            if self.area != area {
                let _ = unsafe {
                    SetWindowPos(
                        child,
                        None,
                        x,
                        y,
                        width,
                        height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                };
                self.area = area;
            }
        }
        let visible = visible && width > 0 && height > 0;
        if self.visible != visible {
            self.visible = visible;
            let _ = unsafe { ShowWindow(child, if visible { SW_SHOWNA } else { SW_HIDE }) };
        }
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        self.target = None;
        if let Some(surface) = self._surface.take() {
            let _ = surface.Close();
        }
        let _ = unsafe { DestroyWindow(HWND(self.window as _)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        time::{Duration, Instant},
    };

    fn riff_chunk(tag: &[u8; 4], bytes: &[u8]) -> Vec<u8> {
        let mut chunk = Vec::new();
        chunk.extend(tag);
        chunk.extend((bytes.len() as u32).to_le_bytes());
        chunk.extend(bytes);
        if bytes.len() % 2 != 0 {
            chunk.push(0);
        }
        chunk
    }

    fn words(values: &[u32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    fn sample_wave() -> Vec<u8> {
        let mut data = b"WAVE".to_vec();
        data.extend(riff_chunk(
            b"fmt ",
            &words(&[0x1_0001, 16_000, 32_000, 0x10_0002]),
        ));
        data.extend(riff_chunk(b"data", &[0; 32_000]));
        riff_chunk(b"RIFF", &data)
    }

    fn sample_video() -> Vec<u8> {
        let (width, height, frames) = (32, 24, 20);
        let frame_bytes = width * height * 4;
        let mut avi = b"AVI ".to_vec();
        let mut header = b"hdrl".to_vec();
        header.extend(riff_chunk(
            b"avih",
            &words(&[
                100_000,
                frame_bytes * 10,
                0,
                0x10,
                frames,
                0,
                1,
                frame_bytes,
                width,
                height,
                0,
                0,
                0,
                0,
            ]),
        ));
        let mut stream = b"strl".to_vec();
        let mut video_header = b"vidsDIB ".to_vec();
        video_header.extend(words(&[
            0,
            0,
            0,
            1,
            10,
            0,
            frames,
            frame_bytes,
            u32::MAX,
            0,
            0,
            width | (height << 16),
        ]));
        stream.extend(riff_chunk(b"strh", &video_header));
        stream.extend(riff_chunk(
            b"strf",
            &words(&[40, width, height, 0x20_0001, 0, frame_bytes, 0, 0, 0, 0]),
        ));
        header.extend(riff_chunk(b"LIST", &stream));
        avi.extend(riff_chunk(b"LIST", &header));
        let mut movie = b"movi".to_vec();
        let mut index = Vec::new();
        for frame in 0..frames {
            index.extend(b"00db");
            index.extend(words(&[0x10, movie.len() as u32, frame_bytes]));
            movie.extend(riff_chunk(
                b"00db",
                &vec![(frame * 11) as u8; frame_bytes as usize],
            ));
        }
        avi.extend(riff_chunk(b"LIST", &movie));
        avi.extend(riff_chunk(b"idx1", &index));
        riff_chunk(b"RIFF", &avi)
    }

    #[test]
    #[ignore = "requires Windows Media Foundation and desktop composition"]
    fn lister_plays_silent_audio_and_creates_a_video_surface() {
        let fixture = tempfile::tempdir().unwrap();
        let parent = crate::plugins::lister::tests::Parent::new();
        for (name, bytes, video) in [
            ("silent.wav", sample_wave(), false),
            ("frames.avi", sample_video(), true),
        ] {
            let file = fixture.path().join(name);
            fs::write(&file, bytes).unwrap();
            let ctx = egui::Context::default();
            let mut player = Player::open(&file, &ctx).unwrap();
            player.player.SetIsMuted(true).unwrap();
            let session = player.player.PlaybackSession().unwrap();
            let deadline = Instant::now() + Duration::from_secs(8);
            let mut started = false;
            loop {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(640.0, 420.0),
                    )),
                    ..Default::default()
                };
                let mut output = ctx.run_ui(input, |ui| {
                    player.ui(ui, ui.max_rect(), Some(parent.0), true);
                });
                output.textures_delta.clear();
                let mut message = MSG::default();
                while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() } {
                    unsafe {
                        DispatchMessageW(&message);
                    }
                }
                if let Some(error) = player.failure.lock().unwrap().as_ref() {
                    panic!("{name}: {error}");
                }
                if let Some(Err(error)) = &player.video {
                    panic!("{name}: {error}");
                }
                if !started && player.loading.is_none() {
                    player.toggle().unwrap();
                    started = true;
                }
                if session.Position().is_ok_and(|time| time.Duration > 0)
                    && (!video || matches!(player.video, Some(Ok(_))))
                {
                    assert_eq!(session.NaturalVideoWidth().unwrap() > 0, video);
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "{name}: playback did not reach the expected media state"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}
