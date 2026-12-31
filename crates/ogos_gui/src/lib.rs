#![recursion_limit = "256"]

use ogos_common::*;
use ogos_config as config;
use config::*;
use ogos_core::*;
use ogos_discord as discord;
use ogos_err::*;
use ogos_proc_macros::*;
use ogos_video as video;

use bytemuck::*;
use cognomen::*;
use concat_string::*;
#[cfg(feature = "hotpath")]
use const_format::*;
use crossbeam::sync::*;
use crossbeam::channel as mpmc;
use discord_rich_presence::*;
use eframe::{
    egui::{
        self,
        containers::scroll_area::{
            ScrollBarVisibility,
            ScrollSource
        },
        theme::*,
        widget_style::*
    },
    egui_wgpu,
    emath::NumExt
};
use fast_image_resize as fir;
use indexmap::*;
use log::*;
use parking_lot::*;
use raw_window_handle::*;
use serde::*;
use std::{
    array,
    cell::*,
    collections::*,
    f64::consts::PI,
    ffi::*,
    fmt::Write,
    fs::{self, *},
    io::{self, Read},
    mem,
    ops::*,
    path::*,
    process::*,
    rc::*,
    sync::{atomic::*, Arc},
    thread,
    time::*
};
use tap::TapOptional;
use range_compare::*;
use strum::*;
use windows::{
    core::PWSTR,
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        UI::{
            Shell::*,
            WindowsAndMessaging::*
        }
    }
};
use winit::window::Window;

const ASPECT_RATIO_3_2: f32 = 1.5;
const BLACKMAN_SUPPORT: f64 = 3.;
const CELL_STROKE: egui::Stroke = egui::Stroke { width: CELL_STROKE_WIDTH, color: egui::Color32::from_rgb(250, 246, 235) };
const CELL_STROKE_WIDTH: f32 = 3.;
const DARK_GRAY: egui::Color32 = egui::Color32::from_gray(27);
const DEFAULT_FRAME_INNER_MARGIN: f32 = 8.;
const DETAILS_ENTRY_COUNT: usize = 64;
const DIM_EDIT_CHAR_COUNT: usize = 4;
const DIM_EDIT_WIDTH: f32 = 61.;
const FRAME_INNER_MARGIN: f32 = 15.;
const GRID_CELL_MARGIN: egui::Margin = egui::Margin { left: 0, right: 30, top: 0, bottom: 30 };
const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp"];
const IMMEDIATE_SIZE: u32 = mem::size_of::<PushConstants>() as u32;
const NIGHT_LIGHT: egui::Rgba = egui::Rgba::from_rgb(1., 0.6, 0.3);
const PCIE_TRANSFER_LIMIT_MIBS: usize = 3840;
const REQUIRES_RESTART: &str = "Requires restart";
const SEPARATOR_STROKE_BRIGHT_GRAY: egui::Color32 = egui::Color32::from_gray(90);
const SEPARATOR_STROKE_DEFAULT_GRAY: egui::Color32 = egui::Color32::from_gray(60);
const SEPARATOR_WIDTH: f32 = 2.;
const SUBMENU_WIDTH_SML: f32 = 216.;
const SUBMENU_WIDTH_LRG: f32 = 260.;

thread_local! {
    static WORKER_THREAD_STATE: RefCell<WorkerThreadState> = RefCell::new({
        let mut resizer = fir::Resizer::new();

        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        unsafe {
            if is_x86_feature_detected!("avx2") {
                resizer.set_cpu_extensions(fir::CpuExtensions::Avx2);
            } else if is_x86_feature_detected!("sse4.1") {
                resizer.set_cpu_extensions(fir::CpuExtensions::Sse4_1);
            }
        }

        WorkerThreadState {
            resizer,
            // src_linear: default!(),
            // dst_linear: default!()
        }
    });
}

type ImageBufResult = Result<ImageBufInfo, (Stage, usize)>;
type Residence = Range<usize>;
type ShouldStream = bool;
type WrittenSize = usize;

#[derive(Clone, Copy, Deserialize, Serialize)]
struct AnimationCache {
    dur: f32,
    kind: AnimationKind
}
impl Default for AnimationCache {
    fn default() -> Self {
        Self {
            dur: 0.37,
            kind: AnimationKind::Cubic
        }
    }
}
impl From<&AnimationInfo> for AnimationCache {
    fn from(value: &AnimationInfo) -> Self {
        Self {
            dur: value.dur,
            kind: value.kind
        }
    }
}

struct AnimationInfo {
    dur: f32,
    dur_text: TextEditBufs,
    kind: AnimationKind,
    target: bool
}
impl AnimationInfo {
    fn get_opacity_forward(&mut self, ui: &mut egui::Ui) -> f32 {
        match self.target {
            true => ui.animate_bool_with_time_and_easing(ui.scope_id().with("animate"), true, self.dur, self.kind.as_easing()),
            false => {
                ui.clear_animations();
                self.target = true; // For future calls

                ui.animate_bool_with_time_and_easing(ui.scope_id().with("animate"), false, self.dur, self.kind.as_easing())
            }
        }
    }

    fn get_opacity(&mut self, ui: &mut egui::Ui) -> f32 {
        ui.animate_bool_with_time_and_easing(ui.scope_id().with("animate"), self.target, self.dur, self.kind.as_easing())
    }
}
impl ClearTextEdits for AnimationInfo {
    fn clear_text_edits(&mut self) {
        self.dur_text.edit.clear();
    }
}
impl From<AnimationCache> for AnimationInfo {
    fn from(value: AnimationCache) -> Self {
        Self {
            dur: value.dur,
            dur_text: default!(),
            kind: value.kind,
            target: true
        }
    }
}

mod cache {
    use super::Cache;
    use ogos_err::*;

    use const_format::*;
    use serde::{
        de::Error as _,
        *
    };
    use serde_json::*;
    use std::{
        fs,
        path::*
    };

        const MIGRATIONS: [Migration; VERSION] = [v0_to_v1];
    pub const VERSION: usize = 1;

    type Migration = fn(&mut Object);
    type Object = Map<String, Value>;

    #[derive(Serialize)]
    pub struct Versioned<'a> {
        pub version: usize,
        #[serde(flatten)]
        pub cache: &'a Cache
    }

    fn for_each_preset(cache: &mut Object, mut f: impl FnMut(&mut Object)) {
        if let Some(entries) = cache.get_mut("entries").and_then(Value::as_object_mut) {
            for entry in entries.values_mut() {
                if let Some(preset) = entry.get_mut("preset").and_then(Value::as_object_mut) {
                    f(preset);
                }
            }
        }
    }

    fn v0_to_v1(cache: &mut Object) {
        if let Some(val) = cache.remove("spring_damper") {
            cache.insert("spring_damper_scroller".into(), val);
        }

        for_each_preset(cache, |preset| {
            if let Some(scale_pc) = preset.get_mut("scale_pc") {
                let old = scale_pc.as_f64().unwrap();
                let new = (old as u32).into();

                *scale_pc = new;
            }

            if let Some(val) = preset.remove("should_hide_cursor") {
                preset.insert("enable_hide_cursor".into(), val);
            }
        });
    }

    pub fn import(path: &Path) -> Res<Cache> {
        let cache = fs::read(path)?;
        let mut cache = from_slice::<Value>(&cache)?;

        let version = match cache.get("version") {
            Some(val) => val.as_u64().ok_or_else(|| Error::custom("cache version is not a uint"))? as usize,
            None => 0
        };
        if version > VERSION {
            return Err(Error::custom(formatcp!("cache version is greater than {}", VERSION)).into())
        }

        for migration in MIGRATIONS[version..].iter() {
            migration(cache.as_object_mut().unwrap());
        }

        let cache = from_value::<Cache>(cache)?;

        Ok(cache)
    }
}

const fn default_grid_cell_size() -> egui::Vec2 { egui::vec2(350., 525.) }
const fn default_details_cell_size() -> egui::Vec2 { egui::vec2(900., 1350.) }
const fn default_lookahead() -> usize { 2 }
const fn default_proximity() -> usize { 1 }
const fn default_true() -> bool { true }

#[derive(Serialize, Deserialize)]
struct Cache {
    library: BTreeSet<PathBuf>,
    #[serde(default)]
    enable_fullscreen: bool,
    #[serde(default)]
    reactive_mode: ReactiveMode,
    #[serde(default)]
    swapchain_kind: SwapchainKind,
    #[serde(default = "default_true")]
    center_window: bool,
    #[serde(default = "default_true")]
    enable_decorations: bool,
    window_inner_extent: Option<Extent2dF>,
    #[serde(default = "default_grid_cell_size")]
    grid_cell_size: egui::Vec2,
    #[serde(default = "default_details_cell_size")]
    details_cell_size: egui::Vec2,
    #[serde(default = "default_lookahead")]
    lookahead: usize,
    #[serde(default = "default_proximity")]
    proximity: usize,
    #[serde(default)]
    animation: AnimationCache,
    #[serde(default)]
    scroll_kind: ScrollKind,
    #[serde(default)]
    ease_in_out_scroller: EaseInOutScrollerCache,
    #[serde(default)]
    spring_damper_scroller: SpringDamperScrollerCache,
    #[serde(default)]
    manga: MangaCache,
    images: IndexSet<Arc<str>>,
    tags: Vec<Rc<str>>,
    entries: HashMap<PathBuf, CacheEntryInfo>,
    #[cfg(feature = "dev")]
    #[serde(default)]
    dev: dev::DevCache
}

#[derive(Serialize, Deserialize)]
struct CacheEntryInfo {
    #[serde(rename = "image")]
    image_i: Option<usize>,
    #[serde(default, skip_serializing_if = "ShouldScale::is_false")]
    should_scale: ShouldScale,
    sort_name: Option<Rc<str>>,
    #[serde(default)]
    tags: Vec<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bookmark: Option<Pivot>,
    preset: Option<Preset>
}

struct ClearingVisitor;
impl<T> FieldVisitor<T> for ClearingVisitor where
    T: ClearTextEdits
{
    fn visit(&mut self, field: &mut T) {
        field.clear_text_edits();
    }
}

#[cfg(feature = "dev")]
mod dev {
    use super::*;

    #[derive(Default)]
    pub struct Extent2dDev {
        pub pos: Extent2dF,
        pub text: Extent2dText
    }

    #[derive(Default, FieldIter)]
    pub struct Extent2dDevs {
        pub grid: Extent2dDev,
        pub details: Extent2dDev,
        pub manga: Extent2dDev
    }

    #[derive(Default)]
    pub struct Dev {
        pub open_win: bool,
        pub win_contains_pointer: bool,
        pub constrain_context_menu_pos: bool,
        pub capture_context_menu_pos: bool,
        pub context_menu_infos: Extent2dDevs,
        pub manga_scroll_offset: Extent2dDev
    }
    impl From<DevCache> for Dev {
        fn from(cache: DevCache) -> Self {
            Self {
                context_menu_infos: Extent2dDevs {
                    grid: Extent2dDev { pos: cache.grid_context_menu_pos, ..default!() },
                    details: Extent2dDev { pos: cache.details_context_menu_pos, ..default!() },
                    manga: Extent2dDev { pos: cache.manga_context_menu_pos, ..default!() }
                },
                ..default!()
            }
        }
    }

    #[derive(Clone, Copy, Default, Serialize, Deserialize)]
    pub struct DevCache {
        #[serde(default)]
        pub grid_context_menu_pos: Extent2dF,
        #[serde(default)]
        pub details_context_menu_pos: Extent2dF,
        #[serde(default)]
        pub manga_context_menu_pos: Extent2dF
    }
    impl From<&Dev> for DevCache {
        fn from(dev: &Dev) -> Self {
            Self {
                grid_context_menu_pos: dev.context_menu_infos.grid.pos,
                details_context_menu_pos: dev.context_menu_infos.details.pos,
                manga_context_menu_pos: dev.context_menu_infos.manga.pos
            }
        }
    }
}

#[derive(Clone)]
struct DirEntryInfo {
    path: PathBuf,
    stem: String,
    file_kind: FileKind
}

#[derive(Clone, Copy, Default, Deserialize, FieldIter, PartialEq, Serialize)]
pub struct Extent2dF {
    pub width: f32,
    pub height: f32
}
impl Extent2dF {
    fn aspect_ratio_v(self) -> f32 {
        self.height / self.width
    }

    fn orientation(self) -> Orientation {
        let aspect_ratio_v = self.height / self.width;

        aspect_ratio_v.into()
    }
}
impl From<[f32; 2]> for Extent2dF {
    fn from(value: [f32; 2]) -> Self {
        Self {
            width: value[0],
            height: value[1]
        }
    }
}
impl From<(f32, f32)> for Extent2dF {
    fn from(value: (f32, f32)) -> Self {
        Self {
            width: value.0,
            height: value.1
        }
    }
}
impl From<(u32, u32)> for Extent2dF {
    fn from(value: (u32, u32)) -> Self {
        Self {
            width: value.0 as f32,
            height: value.1 as f32
        }
    }
}
impl From<Extent2dU> for Extent2dF {
    fn from(value: Extent2dU) -> Self {
        Self {
            width: value.width as f32,
            height: value.height as f32
        }
    }
}
impl From<egui::Pos2> for Extent2dF {
    fn from(value: egui::Pos2) -> Self {
        Self {
            width: value.x,
            height: value.y
        }
    }
}
impl From<egui::Rect> for Extent2dF {
    fn from(value: egui::Rect) -> Self {
        Self {
            width: value.width(),
            height: value.height()
        }
    }
}
impl From<egui::Vec2> for Extent2dF {
    fn from(value: egui::Vec2) -> Self {
        Self {
            width: value.x,
            height: value.y
        }
    }
}
impl From<&mut egui::Vec2> for Extent2dF {
    fn from(value: &mut egui::Vec2) -> Self {
        Self {
            width: value.x,
            height: value.y
        }
    }
}
impl From<&wgpu::Texture> for Extent2dF {
    fn from(value: &wgpu::Texture) -> Self {
        Self {
            width: value.width() as f32,
            height: value.height() as f32
        }
    }
}
impl From<winit::dpi::PhysicalSize<u32>> for Extent2dF {
    fn from(value: winit::dpi::PhysicalSize<u32>) -> Self {
        Self {
            width: value.width as f32,
            height: value.height as f32
        }
    }
}
impl From<Extent2dF> for [f32; 2] {
    fn from(value: Extent2dF) -> Self {
        [value.width, value.height]
    }
}
impl From<Extent2dF> for Extent2dU {
    fn from(value: Extent2dF) -> Self {
        Self {
            width: value.width as u32,
            height: value.height as u32
        }
    }
}
impl From<Extent2dF> for egui::Pos2 {
    fn from(value: Extent2dF) -> Self {
        egui::pos2(value.width, value.height)
    }
}
impl From<Extent2dF> for egui::Vec2 {
    fn from(value: Extent2dF) -> Self {
        egui::vec2(value.width, value.height)
    }
}
impl PartialEq<egui::Vec2> for Extent2dF {
    fn eq(&self, other: &egui::Vec2) -> bool {
        self.width == other.x &&
        self.height == other.y
    }
}

#[derive(Default, FieldIter)]
struct Extent2dText {
    width: TextEditBufs,
    height: TextEditBufs
}
impl Extent2dText {
    fn add_edits(&mut self, ui: &mut egui::Ui, limits: Extent2dTextLimits, hint: Extent2dF) -> Arr<egui::Response, { Self::FIELD_COUNT }> {
        self.fields_mut().zip2(hint.fields())
            .map(|(bufs, dim)| {
                bufs.display.clear();
                write!(bufs.display, "{}", dim).unwrap();

                let text_edit = egui::TextEdit::singleline(&mut bufs.edit)
                    .hint_text(&bufs.display);
                shadow!(text_edit if let Some(char_count) = limits.char_count => text_edit.char_limit(char_count));

                ui.add_sized([limits.width, ui.available_height()], |ui: &mut egui::Ui| {
                    ui.add_enabled(!bufs.disabled, text_edit)
                })
            })
    }

    fn add_edits_with_dim_limits(&mut self, ui: &mut egui::Ui, hint: Extent2dF) -> Arr<egui::Response, { Self::FIELD_COUNT }> {
        let limits = Extent2dTextLimits {
            char_count: Some(DIM_EDIT_CHAR_COUNT),
            width: DIM_EDIT_WIDTH
        };

        self.add_edits(ui, limits, hint)
    }
}
impl CheckReify<'_, { Self::FIELD_COUNT }> for Extent2dText {
    fn check_reify(&mut self, ui: &mut egui::Ui, responses: &Arr<egui::Response, { Self::FIELD_COUNT }>) {
        for (dim, response) in self.fields_mut().zip2_ref(responses) {
            if response.double_clicked() && dim.is_hinting() {
                dim.reify(ui, response.id);
            }
        }
    }
}
impl ClearTextEdits for Extent2dText {
    fn clear_text_edits(&mut self) {
        for dim in self.iter_mut() {
            dim.edit.clear();
        }
    }
}

struct Extent2dTextLimits {
    char_count: Option<usize>,
    width: f32
}

struct FerryImageInfo {
    image_file_name: Arc<str>,
    grid_entry_i: usize,
    op_syncs: ImageOpSyncs,
    tex_ready: Option<PollGroup>
}

struct FerryImagesInfo<'a> {
    ctx: &'a egui::Context,
    thread_pool: &'a Arc<ThreadPool>,
    image_dirs: &'static ImageDirs,
    base_image_kind: BaseImageKind,
    grid_cell_extent: Extent2dF,
    details_cell_extent: Extent2dF,
    grid_ship: mpmc::Sender<ImageBufResult>,
    details_ship: mpmc::Sender<ImageBufResult>,
    ferry_image_infos: Vec<FerryImageInfo>,
    error_sx: mpmc::Sender<String>
}

struct FerryImageInfoManga {
    archive_i: usize,
    image_kind: ImageKind,
    view_i: usize,
    scale: Option<ScaleImageManga>,
    cancel: GenerationIdCheck,
    tex_ready: Option<PollGroup>
}

struct FerryImagesInfoManga<'a> {
    ctx: &'a egui::Context,
    thread_pool: &'a Arc<ThreadPool>,
    archive_path: Arc<PathBuf>,
    ship: mpmc::Sender<ImageBufResult>,
    ferry_image_infos: Vec<FerryImageInfoManga>,
    error_sx: mpmc::Sender<String>
}

struct FerryBaseImageInfo<'a> {
    ctx: egui::Context,
    base_path: &'a Path,
    scaled_path: PathBuf,
    cell_extent: Extent2dF,
    stage: Stage,
    grid_entry_i: usize,
    ship: mpmc::Sender<ImageBufResult>,
    base_lock: Arc<Mutex<()>>,
    base_ready: Option<WaitGroup>,
    scaled_lock: Arc<Mutex<()>>,
    scaled_ready: Arc<RwLock<Option<WaitGroup>>>,
    cancel: &'a GenerationIdCheck,
    tex_ready: Option<PollGroup>,
    error_sx: mpmc::Sender<String>
}

struct FerryImageMangaInfo {
    ctx: egui::Context,
    archive_path: Arc<PathBuf>,
    archive_i: usize,
    image_kind: ImageKind,
    view_i: usize,
    scale: Option<ScaleImageManga>,
    ship: mpmc::Sender<ImageBufResult>,
    cancel: GenerationIdCheck,
    tex_ready: Option<PollGroup>
}

struct FerryScaledImageInfo<'a> {
    ctx: egui::Context,
    path: PathBuf,
    stage: Stage,
    grid_entry_i: usize,
    ship: mpmc::Sender<ImageBufResult>,
    scaled_lock: Arc<Mutex<()>>,
    scaled_ready: Option<WaitGroup>,
    cancel: &'a GenerationIdCheck,
    tex_ready: Option<PollGroup>
}

#[derive(Clone, Default)]
struct GenerationId(Arc<AtomicUsize>);
impl GenerationId {
    fn incr_with_check(&self) -> GenerationIdCheck {
        let id = self.clone();
        let expected = id.fetch_add(1, Ordering::Relaxed) + 1;

        GenerationIdCheck { id, expected }
    }

    fn incr(&self) {
        self.fetch_add(1, Ordering::Relaxed);
    }
}
impl Deref for GenerationId {
    type Target = Arc<AtomicUsize>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[derive(Clone)]
struct GenerationIdCheck {
    id: GenerationId,
    expected: usize
}
impl GenerationIdCheckExt for GenerationIdCheck {
    fn check(&self, signal_ready: Option<&PollGroup>) -> ResVar<()> {
        if self.id.load(Ordering::Relaxed) != self.expected {
            if let Some(ready) = signal_ready {
                ready.signal();
            }

            return Err(ErrVar::Cancel)
        }

        Ok(())
    }
}
impl GenerationIdCheckExt for Option<GenerationIdCheck> {
    fn check(&self, signal_ready: Option<&PollGroup>) -> ResVar<()> {
        if let Some(cancel) = self {
            return cancel.check(signal_ready)
        }

        Ok(())
    }
}

struct GridEntryInfo {
    path: PathBuf,
    stem: Rc<str>,
    sort_name: Option<Rc<str>>,
    file_kind: FileKind,
    image_i: Option<usize>,
    bookmark: Option<Pivot>,
    preset: Option<Preset>
}

struct GridViewCellCounts {
    row: usize,
    max: usize
}

#[derive(Default)]
struct HideCursor {
    anchor_time: Option<Instant>,
    state: HideCursorState
}

#[derive(FieldCount)]
struct ImageDirs {
    base: PathBuf,
    grid: PathBuf,
    details: PathBuf
}
impl ImageDirs {
    fn make_paths(&self, file_name: &Arc<str>) -> [PathBuf; Self::FIELD_COUNT] {
        [
            self.base.join(file_name.as_ref()),
            self.grid.join(file_name.as_ref()).with_added_extension("webp"),
            self.details.join(file_name.as_ref()).with_added_extension("webp")
        ]
    }
}

#[derive(Default)]
struct ImageInfo {
    states: ImageStates,
    pipelines: ImagePipelines,
    syncs: ImageSyncs,
    ref_count: usize
}
impl ImageInfo {
    fn get_ferry_op_syncs_with_incr(&self) -> ImageOpSyncs {
        ImageOpSyncs {
            grid: match self.states.grid {
                ImageState::ShouldScale => {
                    self.pipelines.load_grid.incr();
                    let cancel = self.pipelines.scale_grid.incr_with_check();
                    *self.syncs.grid.file_ready.write() = Some(WaitGroup::new());

                    ImageOpSync::Scale {
                        base_lock: self.syncs.base.file_lock.clone(),
                        base_ready: self.syncs.base.file_ready.read().clone(),
                        scaled_lock: self.syncs.grid.file_lock.clone(),
                        scaled_ready: self.syncs.grid.file_ready.clone(),
                        cancel
                    }
                },
                _ => ImageOpSync::Load {
                    scaled_lock: self.syncs.grid.file_lock.clone(),
                    scaled_ready: self.syncs.grid.file_ready.read().clone(),
                    cancel: self.pipelines.load_grid.incr_with_check()
                }
            },
            details: match self.states.details {
                ImageState::ShouldScale => {
                    self.pipelines.load_details.incr();
                    let cancel = self.pipelines.scale_details.incr_with_check();
                    *self.syncs.details.file_ready.write() = Some(WaitGroup::new());

                    ImageOpSync::Scale {
                        base_lock: self.syncs.base.file_lock.clone(),
                        base_ready: self.syncs.base.file_ready.read().clone(),
                        scaled_lock: self.syncs.details.file_lock.clone(),
                        scaled_ready: self.syncs.details.file_ready.clone(),
                        cancel
                    }
                },
                _ => ImageOpSync::Load {
                    scaled_lock: self.syncs.details.file_lock.clone(),
                    scaled_ready: self.syncs.details.file_ready.read().clone(),
                    cancel: self.pipelines.load_details.incr_with_check()
                }
            }
        }
    }

    fn get_pick_op_syncs_with_incr(&self) -> ImageOpSyncs {
        self.pipelines.load_grid.incr();
        self.pipelines.load_details.incr();

        ImageOpSyncs {
            grid: ImageOpSync::Scale {
                base_lock: self.syncs.base.file_lock.clone(),
                base_ready: None,
                scaled_lock: self.syncs.grid.file_lock.clone(),
                scaled_ready: self.syncs.grid.file_ready.clone(),
                cancel: self.pipelines.scale_grid.incr_with_check()
            },
            details: ImageOpSync::Scale {
                base_lock: self.syncs.base.file_lock.clone(),
                base_ready: None,
                scaled_lock: self.syncs.details.file_lock.clone(),
                scaled_ready: self.syncs.details.file_ready.clone(),
                cancel: self.pipelines.scale_details.incr_with_check()
            }
        }
    }

    fn should_scale(&self) -> ShouldScale {
        ShouldScale {
            grid: matches!(self.states.grid, ImageState::ShouldScale),
            details: matches!(self.states.details, ImageState::ShouldScale)
        }
    }
}

struct ImageBufInfo {
    image: image::RgbaImage,
    stage: Stage,
    index: usize,
    cancel: GenerationIdCheck,
    tex_ready: Option<PollGroup>
}

struct ImageOpSyncs {
    grid: ImageOpSync,
    details: ImageOpSync
}

#[derive(Default)]
struct ImagePipelines {
    copy: GenerationId,
    remove: GenerationId,
    scale_grid: GenerationId,
    scale_details: GenerationId,
    load_grid: GenerationId,
    load_details: GenerationId
}
impl ImagePipelines {
    fn incr_all_for_remove(&self) -> GenerationIdCheck {
        self.copy.incr();
        self.incr_ferry();

        self.remove.incr_with_check()
    }

    fn incr_ferry(&self) {
        self.load_grid.incr();
        self.load_details.incr();
        self.scale_grid.incr();
        self.scale_details.incr();
    }
}

#[derive(Default, FieldCount)]
struct ImageStates {
    grid: ImageState,
    details: ImageState
}
impl IntoIterator for ImageStates {
    type Item = ImageState;
    type IntoIter = ImageStatesIntoIter;

    fn into_iter(self) -> Self::IntoIter {
        ImageStatesIntoIter {
            index: 0,
            grid: Some(self.grid),
            details: Some(self.details)
        }
    }
}

struct ImageStatesIntoIter {
    index: usize,
    grid: Option<ImageState>,
    details: Option<ImageState>
}
impl Iterator for ImageStatesIntoIter {
    type Item = ImageState;

    fn next(&mut self) -> Option<Self::Item> {
        const END: usize = ImageStates::FIELD_COUNT;

        let ret = match self.index {
            0 => self.grid.take(),
            1 => self.details.take(),
            _end @ END.. => return None
        };

        self.index += 1;

        ret
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = ImageStates::FIELD_COUNT - self.index;

        (rem, Some(rem))
    }
}

#[derive(Clone, Default)]
struct ImageSync {
    file_lock: Arc<Mutex<()>>,
    file_ready: Arc<RwLock<Option<WaitGroup>>>
}
impl ImageSync {
    fn new() -> Self {
        Self {
            file_lock: Arc::new(Mutex::new(())),
            file_ready: Arc::new(RwLock::new(Some(WaitGroup::new())))
        }
    }
}

#[derive(Default, FieldIter)]
struct ImageSyncs {
    base: ImageSync,
    grid: ImageSync,
    details: ImageSync
}
impl ImageSyncs {
    fn new() -> Self {
        Self {
            base: ImageSync::new(),
            grid: ImageSync::new(),
            details: ImageSync::new()
        }
    }

    fn signal_all(&self) {
        for sync in self.iter() {
            sync.file_ready.write().signal();
        }
    }

    fn signal_ferry(&self) {
        self.grid.file_ready.write().signal();
        self.details.file_ready.write().signal();
    }
}

struct IrisInfo {
    wgpu: egui_wgpu::RenderState,
    tex: wgpu::Texture,
    tex_id: egui::TextureId,
    index: usize,
    cancel: GenerationIdCheck,
    dst_extent: Extent2dF,
    scaler: Arc<Scaler>,
    ship: mpmc::Sender<ScaledTexManga>,
    to_thanatos: mpmc::Sender<Soul>
}

struct LateInit<T> {
    inner: Option<T>
}
impl<T> LateInit<T> {
    fn set(&mut self, value: T) {
        self.inner = Some(value);
    }
}
impl<T> Default for LateInit<T> {
    fn default() -> Self {
        Self { inner: default!() }
    }
}
impl<T> Deref for LateInit<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        self.inner.as_ref().unwrap()
    }
}

#[derive(Default, FieldVisit)]
struct Manga {
    archive: LateInit<zip::ZipArchive<io::BufReader<fs::File>>>,
    archive_path: LateInit<Arc<PathBuf>>,
    archive_pages: Vec<ArchivePageInfo>,
    archive_pages_width: f32, // Hang on to this to get view width later on when resizing
    view: Vec<ViewPageInfo>,
    view_extent: Extent2dF,
    visible_view: Range<usize>,
    context_menu_is_open: bool,
    remember_settings: bool,
    enable_hide_cursor: Option<HideCursor>,
    hide_cursor_after: f32,
    hide_cursor_dead_zone: f32,
    secondary_drag_anchor_pos: egui::Pos2,
    night_light_alpha_pc: f32,
    night_light_tint: egui::Rgba,
    white_level_pc: f32,
    background_level_pc: f32,
    scale_pc: u32,
    filter: FilterAccel,
    scroll_mode: ScrollMode,
    scroll_kind: ScrollKind,
    scroll_offset: egui::Vec2,
    scroll_offset_y_anchor: Option<f32>,
    go_to_scroll_offset_y: Option<f32>,
    #[field_visit = "visit_context_menu_text_edits"]
    ease_in_out_scroller: EaseInOutScroller,
    #[field_visit = "visit_context_menu_text_edits"]
    spring_damper_scroller: SpringDamperScroller,
    #[field_visit = "visit_context_menu_text_edits"]
    auto_scroller: SpringDamperScroller,
    auto_scroll_vel: f32,
    refresh_layout: Option<MangaLayoutInfo>,
    stop_kinesis: bool,
    residence: Range<usize>,
    stream: Stream,
    poll_ready: Option<PollGroup>,
    to_thanatos: LateInit<mpmc::Sender<Soul>>
}
impl Manga {
    fn new(info: MangaInfo) -> Self {
        let MangaInfo { scroll_kind, ease_in_out_scroller, spring_damper_scroller, auto_scroller, stop_kinesis } = info;

        Self {
            hide_cursor_after: 1.,
            hide_cursor_dead_zone: 50.,
            night_light_tint: egui::Rgba::WHITE,
            white_level_pc: 100.,
            background_level_pc: 100.,
            scale_pc: 100,
            scroll_kind,
            ease_in_out_scroller,
            spring_damper_scroller,
            auto_scroller,
            stop_kinesis,
            ..default!()
        }
    }

    fn reset(mut self) -> Self {
        self.spring_damper_scroller.stop();
        self.stop_kinesis = true;

        for page_info in self.view {
            page_info.gen_id.incr();

            if let ImageStateManga::Ready { tex_id, .. } = page_info.image_state {
                self.to_thanatos.send(Soul::TexId(tex_id)).unwrap();
            }
        }

        let manga_info = MangaInfo {
            scroll_kind: self.scroll_kind,
            ease_in_out_scroller: self.ease_in_out_scroller,
            spring_damper_scroller: self.spring_damper_scroller,
            auto_scroller: self.auto_scroller,
            stop_kinesis: self.stop_kinesis
        };

        Self::new(manga_info)
    }

    fn apply_preset(&mut self, preset: &Preset) {
        let Preset {
            scale_pc,
            filter,
            night_light_alpha_pc,
            night_light_tint,
            white_level_pc,
            background_level_pc,
            enable_hide_cursor,
            hide_cursor_after,
            hide_cursor_dead_zone
        } = *preset;

        self.scale_pc = scale_pc;
        self.filter = filter;
        self.night_light_alpha_pc = night_light_alpha_pc;
        self.night_light_tint = night_light_tint;
        self.white_level_pc = white_level_pc;
        self.background_level_pc = background_level_pc;
        self.enable_hide_cursor = enable_hide_cursor.then_some(default!());
        self.hide_cursor_after = hide_cursor_after;
        self.hide_cursor_dead_zone = hide_cursor_dead_zone;
    }

    fn make_preset(&mut self) -> Preset {
        Preset {
            scale_pc: self.scale_pc,
            filter: self.filter,
            night_light_alpha_pc: self.night_light_alpha_pc,
            night_light_tint: self.night_light_tint,
            white_level_pc: self.white_level_pc,
            background_level_pc: self.background_level_pc,
            enable_hide_cursor: self.enable_hide_cursor.is_some(),
            hide_cursor_after: self.hide_cursor_after,
            hide_cursor_dead_zone: self.hide_cursor_dead_zone
        }
    }

    fn flag_restream(&mut self, ui: &mut egui::Ui, scale_pc: u32, viewport: egui::Rect) {
        if scale_pc == 100 && self.scale_pc == 100 {
            return
        }

        self.scale_pc = scale_pc;
        self.refresh_layout = Some(MangaLayoutInfo { viewport });

        ui.close();
    }
}

#[derive(Default)]
struct MangaInfo {
    scroll_kind: ScrollKind,
    ease_in_out_scroller: EaseInOutScroller,
    spring_damper_scroller: SpringDamperScroller,
    auto_scroller: SpringDamperScroller,
    stop_kinesis: bool
}

struct MangaLayoutInfo {
    viewport: egui::Rect
}

#[derive(Deserialize, Serialize)]
#[serde(default)]
struct MangaCache {
    scroll_kind: ScrollKind,
    ease_in_out_scroller: EaseInOutScrollerCache,
    spring_damper_scroller: SpringDamperScrollerCache,
    auto_scroller: AutoScrollerCache
}
impl Default for MangaCache {
    fn default() -> Self {
        Self {
            scroll_kind: ScrollKind::SpringDamper,
            ease_in_out_scroller: EaseInOutScrollerCache::default_manga(),
            spring_damper_scroller: SpringDamperScrollerCache::default_manga(),
            auto_scroller: default!()
        }
    }
}

struct ArchivePageInfo {
    name: String,
    index: usize,
    image_kind: ImageKind,
    extent: Extent2dF
}

struct ViewPageInfo {
    archive_i: usize,
    image_kind: ImageKind,
    offset: f32,
    extent: Extent2dF,
    image_state: ImageStateManga,
    gen_id: GenerationId
}

struct PartialTex {
    tex: wgpu::Texture,
    tex_id: egui::TextureId,
    captive: Option<(image::RgbaImage, Option<PollGroup>)>,
    stage: Stage,
    index: usize,
    cancel: GenerationIdCheck,
    offset: usize,
    row_size: usize,
    chunk_row_count: usize
}

struct PendingTagOp {
    tag: Rc<str>,
    op: TagOp
}

/// Page coords of the viewport center
#[derive(Clone, Copy, Deserialize, Serialize)]
struct Pivot {
    page_i: usize,
    page_inset_pc: f32
}

#[derive(Default)]
struct PointerState {
    primary_pressed: bool,
    secondary_pressed: bool
}

#[derive(Default)]
struct PointerStateManga {
    hover_pos: Option<egui::Pos2>,
    pointer_moved: bool,
    primary_down: bool,
    secondary_down: bool,
    primary_pressed: bool,
    secondary_pressed: bool,
    middle_pressed: bool,
    secondary_released: bool,
    extra2_released: bool
}

pub struct PollGroup {
    count: Arc<AtomicUsize>,
}
impl PollGroup {
    fn new() -> Self {
        Self {
            count: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn is_ready(&self) -> bool {
        self.count.load(Ordering::Relaxed) == 0
    }

    fn signal(&self) {
        self.count.fetch_sub(1, Ordering::Relaxed);
    }
}
impl Clone for PollGroup {
    fn clone(&self) -> Self {
        self.count.fetch_add(1, Ordering::Relaxed);

        Self {
            count: self.count.clone()
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Preset {
    scale_pc: u32,
    filter: FilterAccel,
    night_light_alpha_pc: f32,
    night_light_tint: egui::Rgba,
    white_level_pc: f32,
    background_level_pc: f32,
    enable_hide_cursor: bool,
    hide_cursor_after: f32,
    hide_cursor_dead_zone: f32
}

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct PushConstants {
    render_pass_kind: [u32; 2],
    src_tex_extent: [f32; 2],
    dst_tex_extent: [f32; 2]
}

struct RemoveImageFileInfo {
    file_name: Arc<str>,
    file_locks: [Arc<Mutex<()>>; ImageSyncs::FIELD_COUNT],
    cancel: GenerationIdCheck
}

struct ResetResidence {
    row_cell_count: usize,
    visible_cell_count: usize
}

struct ScaleImageManga {
    extent: Extent2dF,
    filter: fir::FilterType
}

struct ScaledTexManga {
    tex_id: egui::TextureId,
    index: usize,
    cancel: GenerationIdCheck,
    extent: Extent2dF
}

struct Scaler {
    nearest_sampler: wgpu::Sampler,
    linear_sampler: wgpu::Sampler,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler_render_pipeline: wgpu::RenderPipeline,
    blackman_render_pipeline0: wgpu::RenderPipeline,
    blackman_render_pipeline1: wgpu::RenderPipeline
}
impl Scaler {
    fn new(device: &wgpu::Device) -> Self {
        use wgpu::*;

        let nearest_sampler_desc = SamplerDescriptor {
            label: None,
            address_mode_u: AddressMode::ClampToEdge,
            address_mode_v: AddressMode::ClampToEdge,
            address_mode_w: AddressMode::ClampToEdge,
            mag_filter: FilterMode::Nearest,
            min_filter: FilterMode::Nearest,
            mipmap_filter: MipmapFilterMode::Nearest,
            lod_min_clamp: 0.,
            lod_max_clamp: 0.,
            compare: None,
            anisotropy_clamp: 1,
            border_color: None
        };
        let linear_sampler_desc = SamplerDescriptor {
            label: None,
            address_mode_u: AddressMode::ClampToEdge,
            address_mode_v: AddressMode::ClampToEdge,
            address_mode_w: AddressMode::ClampToEdge,
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            mipmap_filter: MipmapFilterMode::Linear,
            lod_min_clamp: 0.,
            lod_max_clamp: 0.,
            compare: None,
            anisotropy_clamp: 1,
            border_color: None
        };
        let nearest_sampler = device.create_sampler(&nearest_sampler_desc);
        let linear_sampler = device.create_sampler(&linear_sampler_desc);

        let bind_group_layout_desc = BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                BindGroupLayoutEntry {
                    binding: 0,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Texture {
                        sample_type: TextureSampleType::Float { filterable: true },
                        view_dimension: TextureViewDimension::D2,
                        multisampled: false
                    },
                    count: None
                },
                BindGroupLayoutEntry {
                    binding: 1,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Sampler(SamplerBindingType::Filtering),
                    count: None
                }
            ]
        };
        let bind_group_layout = device.create_bind_group_layout(&bind_group_layout_desc);

        let shader_module_desc = wgpu::include_spirv!("../../../assets/scale.spv");
        let shader_module = device.create_shader_module(shader_module_desc);

        let sampler_render_pipeline = create_sampler_render_pipeline(device, &bind_group_layout, &shader_module);
        let blackman_render_pipelines = create_blackman_render_pipelines(device, &bind_group_layout, &shader_module);

        Self {
            nearest_sampler,
            linear_sampler,
            bind_group_layout,
            sampler_render_pipeline,
            blackman_render_pipeline0: blackman_render_pipelines.0,
            blackman_render_pipeline1: blackman_render_pipelines.1
        }
    }
}

struct ScrollAreaInfo {
    scroll_source: ScrollSource,
    drag_by: egui::PointerButton,
    allow_kinesis: bool,
    scroll_offset: egui::Vec2,
    scroll_multiplier: egui::Vec2
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
struct ShouldScale {
    grid: bool,
    details: bool
}
impl ShouldScale {
    #[allow(clippy::trivially_copy_pass_by_ref)]
    fn is_false(&self) -> bool {
        !self.grid && !self.details
    }
}

#[derive(Default)]
struct EaseInOutScroller {
    multiplier: f32,
    multiplier_text: TextEditBufs
}
impl ClearTextEdits for EaseInOutScroller {
    fn clear_text_edits(&mut self) {
        self.multiplier_text.edit.clear();
    }
}
impl From<EaseInOutScrollerCache> for EaseInOutScroller {
    fn from(value: EaseInOutScrollerCache) -> Self {
        Self {
            multiplier: value.multiplier,
            multiplier_text: TextEditBufs { display: format!("{}", value.multiplier), ..default!() }
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct EaseInOutScrollerCache {
    multiplier: f32
}
impl EaseInOutScrollerCache {
    const fn default_manga() -> Self {
        Self {
            multiplier: 5.
        }
    }
}
impl Default for EaseInOutScrollerCache {
    fn default() -> Self {
        Self {
            multiplier: 3.0
        }
    }
}
impl From<&EaseInOutScroller> for EaseInOutScrollerCache {
    fn from(value: &EaseInOutScroller) -> Self {
        Self {
            multiplier: value.multiplier
        }
    }
}

#[derive(Default, FieldVisit)]
struct SpringDamperScroller {
    multiplier: f32,
    pos: f32,
    vel: f32,
    /// Target
    equilibrium_pos: f32,
    displacement: f32,
    delta: f32,

    /// Omega, ω, stiffness
    angular_frequency: f32,
    /// Zeta, ζ, bounce reciprocal
    damping_ratio: f32,

    pos_pos_coef: f32,
    pos_vel_coef: f32,
    vel_pos_coef: f32,
    vel_vel_coef: f32,

    should_smooth: bool,
    #[field_visit = "visit_text_edits"]
    multiplier_text: TextEditBufs,
    #[field_visit = "visit_text_edits"]
    stiffness_text: TextEditBufs,
    #[field_visit = "visit_text_edits"]
    bounce_text: TextEditBufs
}
impl SpringDamperScroller {
    fn step(&mut self, ui: &mut egui::Ui, dt: f32, equilibrium_offset: f32) {
        const EPSILON: f32 = 0.0001;

        if equilibrium_offset == 0. && self.vel == 0. {
            return
        }

        self.equilibrium_pos -= equilibrium_offset;

        // Force values into legal range
        let angular_frequency = self.angular_frequency.max(0.);
        let damping_ratio = self.damping_ratio.max(0.);

        // If there is no angular frequency, the spring will not move and we can return identity
        if angular_frequency < EPSILON {
            self.pos_pos_coef = 1.;
            self.pos_vel_coef = 0.;
            self.vel_pos_coef = 0.;
            self.vel_vel_coef = 1.;

            return
        }

        if damping_ratio > 1. + EPSILON { // Over-damped
            let za = -angular_frequency * damping_ratio;
            let zb = angular_frequency * (damping_ratio * damping_ratio - 1.).sqrt();
            let z1 = za - zb;
            let z2 = za + zb;

            let e1 = (z1 * dt).exp();
            let e2 = (z2 * dt).exp();

            let inv_2zb = 1. / (2. * zb); // = 1 / (z2 - z1)

            let e1_over_2zb = e1 * inv_2zb;
            let e2_over_2zb = e2 * inv_2zb;

            let z1e1_over_2zb = z1 * e1_over_2zb;
            let z2e2_over_2zb = z2 * e2_over_2zb;

            self.pos_pos_coef =  e1_over_2zb * z2 - z2e2_over_2zb + e2;
            self.pos_vel_coef = -e1_over_2zb      + e2_over_2zb;
            self.vel_pos_coef = (z1e1_over_2zb - z2e2_over_2zb + e2) * z2;
            self.vel_vel_coef = -z1e1_over_2zb + z2e2_over_2zb;
        } else if damping_ratio < 1. - EPSILON { // Under-damped
            let omega_zeta = angular_frequency * damping_ratio;
            let alpha      = angular_frequency * (1. - damping_ratio * damping_ratio).sqrt();

            let exp_term = (-omega_zeta * dt).exp();
            let cos_term = (alpha * dt).cos();
            let sin_term = (alpha * dt).sin();

            let inv_alpha = 1. / alpha;

            let exp_sin = exp_term * sin_term;
            let exp_cos = exp_term * cos_term;
            let exp_omega_zeta_sin_over_alpha = exp_term * omega_zeta * sin_term * inv_alpha;

            self.pos_pos_coef = exp_cos + exp_omega_zeta_sin_over_alpha;
            self.pos_vel_coef = exp_sin * inv_alpha;
            self.vel_pos_coef = -exp_sin * alpha - omega_zeta * exp_omega_zeta_sin_over_alpha;
            self.vel_vel_coef =  exp_cos - exp_omega_zeta_sin_over_alpha;
        } else { // Critically damped
            let exp_term      = (-angular_frequency * dt).exp();
            let time_exp      = dt * exp_term;
            let time_exp_freq = time_exp * angular_frequency;

            self.pos_pos_coef = time_exp_freq + exp_term;
            self.pos_vel_coef = time_exp;
            self.vel_pos_coef = -angular_frequency * time_exp_freq;
            self.vel_vel_coef = -time_exp_freq + exp_term;
        }

        let old_pos = self.pos;
        let old_vel = self.vel;
        self.displacement = self.pos - self.equilibrium_pos; // Update in equilibrium relative space

        self.pos = self.pos_pos_coef * self.displacement + self.pos_vel_coef * old_vel + self.equilibrium_pos;
        self.vel = self.vel_pos_coef * self.displacement + self.vel_vel_coef * old_vel;

        self.delta = self.pos - old_pos;

        if self.delta.abs() < EPSILON {
            self.stop();
        } else {
            ui.request_repaint();
        }
    }

    fn stop(&mut self) {
        self.pos = 0.;
        self.vel = 0.;
        self.equilibrium_pos = 0.;
        self.delta = 0.;
    }

    fn update_bounce(&mut self, bounce: f32) {
        let zeta = bounce.recip();
        self.damping_ratio = zeta;
    }

    fn update_stiffness(&mut self, stiffness: f32) {
        self.angular_frequency = stiffness;
    }

    fn update_display(&mut self) {
        self.multiplier_text.display.clear();
        self.stiffness_text.display.clear();
        self.bounce_text.display.clear();

        write!(self.multiplier_text.display, "{:.2}", self.multiplier).unwrap();
        write!(self.stiffness_text.display, "{}", self.angular_frequency).unwrap();
        write!(self.bounce_text.display, "{:.2}", self.damping_ratio.recip()).unwrap();
    }
}
impl ClearTextEdits for SpringDamperScroller {
    fn clear_text_edits(&mut self) {
        self.visit_text_edits(ClearingVisitor);
    }
}
impl From<SpringDamperScrollerCache> for SpringDamperScroller {
    fn from(value: SpringDamperScrollerCache) -> Self {
        Self {
            multiplier: value.multiplier,
            angular_frequency: value.angular_frequency,
            damping_ratio: value.damping_ratio,
            should_smooth: value.should_smooth,
            multiplier_text: TextEditBufs { display: format!("{}", value.multiplier), ..default!() },
            stiffness_text: TextEditBufs { display: format!("{}", value.angular_frequency), ..default!() },
            bounce_text: TextEditBufs { display: format!("{}", value.damping_ratio), ..default!() },
            ..default!()
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct AutoScrollerCache {
    multiplier: f32
}
impl Default for AutoScrollerCache {
    fn default() -> Self {
        Self {
            multiplier: 1.0
        }
    }
}
impl From<&SpringDamperScroller> for AutoScrollerCache {
    fn from(value: &SpringDamperScroller) -> Self {
        Self {
            multiplier: value.multiplier
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct SpringDamperScrollerCache {
    multiplier: f32,
    angular_frequency: f32,
    damping_ratio: f32,
    should_smooth: bool
}
impl SpringDamperScrollerCache {
    const fn default_manga() -> Self {
        Self {
            multiplier: 9.,
            angular_frequency: 40.,
            damping_ratio: 1. / 0.4,
            should_smooth: true
        }
    }
}
impl Default for SpringDamperScrollerCache {
    fn default() -> Self {
        Self {
            multiplier: 5.,
            angular_frequency: 60.,
            damping_ratio: 1. / 0.6,
            should_smooth: false
        }
    }
}
impl From<&SpringDamperScroller> for SpringDamperScrollerCache {
    fn from(value: &SpringDamperScroller) -> Self {
        Self {
            multiplier: value.multiplier,
            angular_frequency: value.angular_frequency,
            damping_ratio: value.damping_ratio,
            should_smooth: value.should_smooth
        }
    }
}

#[derive(Default)]
struct Stream {
    drop: HashSet<usize>,
    load_first: HashSet<usize>,
    load_after: HashSet<usize>
}
impl Stream {
    fn clear(&mut self) {
        self.drop.clear();
        self.load_first.clear();
        self.load_after.clear();
    }

    fn flatten_drop(&mut self, drop: Range<usize>, grid_view: &[usize]) {
        self.drop.clear();

        for grid_view_i in drop {
            let grid_entry_i = grid_view[grid_view_i];

            self.drop.insert(grid_entry_i);
        }
    }

    fn flatten_load(&mut self, load: Range<usize>, visible: Range<usize>, grid_view: &[usize]) {
        self.load_first.clear();
        self.load_after.clear();

        for grid_view_i in load {
            let grid_entry_i = grid_view[grid_view_i];
            let overlap = self.drop.remove(&grid_entry_i);

            if !overlap {
                if visible.contains(&grid_view_i) {
                    self.load_first.insert(grid_entry_i);
                } else {
                    self.load_after.insert(grid_entry_i);
                }
            }
        }
    }

    fn flatten_refresh(&mut self, stream_builder: StreamBuilder, visible: Range<usize>, grid_view: &[usize]) {
        self.flatten_drop(stream_builder.drop, grid_view);
        self.flatten_load(stream_builder.load, visible, grid_view);
    }

    fn refresh_manga(&mut self, stream_builder: StreamBuilder, visible: Range<usize>) {
        self.clear();

        for view_i in stream_builder.drop {
            self.drop.insert(view_i);
        }

        for view_i in stream_builder.load {
            let overlap = self.drop.remove(&view_i);

            if !overlap {
                if visible.contains(&view_i) {
                    self.load_first.insert(view_i);
                } else {
                    self.load_after.insert(view_i);
                }
            }
        }
    }
}

#[derive(Default)]
struct StreamBuilder {
    drop: Range<usize>,
    load: Range<usize>
}
impl StreamBuilder {
    fn with_drop(mut self, drop: Range<usize>) -> Self {
        self.drop = drop;

        self
    }

    fn with_load(mut self, load: Range<usize>) -> Self {
        self.load = load;

        self
    }
}

struct TextEditAlign;
impl StyleProvider<TextEditStyle> for TextEditAlign {
    fn style(&mut self, modifiers: &StyleArgs<'_>) -> TextEditStyle {
        let mut style: TextEditStyle = DefaultStyle.style(modifiers);

        // Force default alignment
        style.atom_layout.align2 = None;

        style
    }
}

#[derive(Default)]
struct TextEditBufs {
    display: String,
    edit: String,
    disabled: bool
}
impl<'a> AsView<'a, TextEditBufsView<'a>> for TextEditBufs {
    fn as_view(&'a mut self) -> TextEditBufsView<'a> {
        TextEditBufsView {
            edit: &mut self.edit,
            display: &self.display
        }
    }
}
impl<'a> CheckReify<'a, { Self::RESPONSE_COUNT }> for TextEditBufs {
    fn check_reify(&'a mut self, ui: &mut egui::Ui, response: &Arr<egui::Response, { Self::RESPONSE_COUNT }>) {
        self.as_view().check_reify(ui, response);
    }
}
impl ClearTextEdits for TextEditBufs {
    fn clear_text_edits(&mut self) {
        self.edit.clear();
    }
}
impl IsHinting for TextEditBufs {
    fn is_hinting(&self) -> bool {
        self.edit.is_empty() && !self.display.is_empty()
    }
}
impl ResponseCount for TextEditBufs {
    const RESPONSE_COUNT: usize = 1;
}

#[derive(FieldCount)]
struct TextEditBufsView<'a> {
    edit: &'a mut String,
    display: &'a str
}
impl<'a> AsView<'a, Self> for TextEditBufsView<'a> {
    fn as_view(&'a mut self) -> Self {
        Self {
            edit: self.edit,
            display: self.display
        }
    }
}
impl<'a> CheckReify<'a, { TextEditBufsView::RESPONSE_COUNT }> for TextEditBufsView<'a> {
    fn check_reify(&'a mut self, ui: &mut egui::Ui, response: &Arr<egui::Response, { TextEditBufsView::RESPONSE_COUNT }>) {
        if response.double_clicked() && self.is_hinting() {
            self.reify(ui, response.id);
        }
    }
}
impl IsHinting for TextEditBufsView<'_> {
    fn is_hinting(&self) -> bool {
        self.edit.is_empty() && !self.display.is_empty()
    }
}
impl ResponseCount for TextEditBufsView<'_> {
    const RESPONSE_COUNT: usize = 1;
}

type Job = Box<dyn FnOnce() + Send + 'static>;

struct ThreadPool {
    high_priority: mpmc::Sender<Job>,
    low_priority: mpmc::Sender<Job>,
}
impl ThreadPool {
    fn enqueue_high<Op: FnOnce() + Send + 'static>(&self, job: Op) {
        self.high_priority.send(Box::new(job)).unwrap();
    }

    fn enqueue_low<Op: FnOnce() + Send + 'static>(&self, job: Op) {
        self.low_priority.send(Box::new(job)).unwrap();
    }
}

struct WheelState {
    wheel_delta_raw: f32,
    wheel_delta_smoothed: f32
}

struct WorkerThreadState {
    resizer: fir::Resizer,
    // src_linear: Vec<f32>,
    // dst_linear: Vec<f32>
}

struct WriteTex {
    tex: wgpu::Texture,
    captive: Option<(image::RgbaImage, Option<PollGroup>)>,
    offset: usize,
    row_count: usize,
    last_write: bool
}

fn quartic_out(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(4)
}

#[derive(Clone, Cognomen, Copy, Deserialize, EnumIter, PartialEq, Serialize)]
#[cognomen(PascalCase)]
pub enum AnimationKind {
    Linear,
    Quadratic,
    Cubic,
    Quartic,
    Circular
}
impl AnimationKind {
    pub fn as_easing(&self) -> fn(f32) -> f32 {
        use eframe::egui::emath::easing::*;

        match self {
            Self::Linear => linear,
            Self::Quadratic => quadratic_out,
            Self::Cubic => cubic_out,
            Self::Quartic => quartic_out,
            Self::Circular => circular_out
        }
    }
}

#[derive(Clone)]
enum BaseImageKind {
    Picked { path: PathBuf },
    Cached
}

enum ImageOpSync {
    Scale {
        base_lock: Arc<Mutex<()>>,
        base_ready: Option<WaitGroup>,
        scaled_lock: Arc<Mutex<()>>,
        scaled_ready: Arc<RwLock<Option<WaitGroup>>>,
        cancel: GenerationIdCheck
    },
    Load {
        scaled_lock: Arc<Mutex<()>>,
        scaled_ready: Option<WaitGroup>,
        cancel: GenerationIdCheck
    }
}

#[derive(Copy, Clone, Deserialize, Serialize)]
enum FilterAccel {
    Cpu(CpuFilter),
    Gpu(GpuFilter)
}
impl Default for FilterAccel {
    fn default() -> Self {
        Self::Gpu(GpuFilter::Blackman3)
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
enum CpuFilter {
    Box,
    Bilinear,
    Blackman3,
    Hamming,
    CatmullRom,
    Mitchell,
    Gaussian,
    Lanczos3
}
impl From<CpuFilter> for fir::FilterType {
    fn from(value: CpuFilter) -> Self {
        match value {
            CpuFilter::Box => Self::Box,
            CpuFilter::Bilinear => Self::Bilinear,
            CpuFilter::Blackman3 => Self::Custom(blackman_filter_fir()),
            CpuFilter::Hamming => Self::Hamming,
            CpuFilter::CatmullRom => Self::CatmullRom,
            CpuFilter::Mitchell => Self::Mitchell,
            CpuFilter::Gaussian => Self::Gaussian,
            CpuFilter::Lanczos3 => Self::Lanczos3,
        }
    }
}

#[repr(u32)]
#[derive(Clone, Copy, Deserialize, Serialize)]
enum GpuFilter {
    Nearest,
    Bilinear,
    Blackman3
}

enum GridViewOp {
    Refresh,
    Reset
}

pub enum GuiKind {
    Info { msg: String },
    MediaBrowser
}

#[derive(Default)]
enum HideCursorState {
    #[default]
    Waiting,
    Hiding { anchor_pos: egui::Pos2 }
}

#[derive(Clone, Copy)]
enum ImageKind {
    Jpeg,
    Png,
    Webp
}

#[derive(Default)]
enum ImageState {
    #[default]
    None,
    ShouldScale,
    Ready { tex_id: egui::TextureId, extent: Extent2dF },
    Failed
}
impl From<ImageStateManga> for ImageState {
    fn from(value: ImageStateManga) -> Self {
        match value {
            ImageStateManga::Ready { tex_id, extent } =>
                Self::Ready { tex_id, extent },
            _ => default!()
        }
    }
}

#[derive(Default)]
enum ImageStateManga {
    #[default]
    None,
    Ready { tex_id: egui::TextureId, extent: Extent2dF },
    Failed
}

#[derive(Clone, Copy, Debug)]
enum Orientation {
    Tall,
    Wide
}
impl From<f32> for Orientation {
    fn from(value: f32) -> Self {
        match value < ASPECT_RATIO_3_2 {
            true => Self::Wide,
            false => Self::Tall
        }
    }
}

#[derive(Clone, Cognomen, Copy, Default, Deserialize, PartialEq, Serialize)]
#[cognomen(PascalCase)]
enum ReactiveMode {
    On,
    Off,
    #[default]
    Windowed
}

#[derive(Clone, Copy)]
#[repr(u32)]
enum RenderPassKind {
    Horizontal,
    Vertical
}

enum Request {
    ClearSelection,
    GoBack,
    #[cfg(feature = "dev")]
    OpenDevWin
}

#[derive(Clone, Copy, Default)]
enum ScrollMode {
    Auto,
    #[default]
    Normal
}
impl ScrollMode {
    fn toggle(&mut self) {
        match self {
            Self::Auto => *self = Self::Normal,
            Self::Normal => *self = Self::Auto
        }
    }
}

#[derive(Clone, Copy)]
enum SelectionKind {
    Single,
    Multi
}

#[derive(Clone, Copy, Default, PartialEq, Deserialize, Serialize)]
enum ScrollKind {
    EaseInOut,
    #[default]
    SpringDamper
}

enum Soul {
    RgbaImage(image::RgbaImage),
    TexId(egui::TextureId)
}

#[derive(VarLabels)]
#[var_labels(suffix(intro_labels = ":"))]
enum Stage {
    Grid,
    Details,
    Manga
}

#[derive(Clone, Cognomen, Copy, Default, Deserialize, PartialEq, Serialize)]
#[cognomen(PascalCase)]
enum SwapchainKind {
    Native,
    #[default]
    Dxgi
}

enum TagOp {
    Rename,
    Remove
}

#[derive(Default)]
enum ViewKind {
    #[default]
    Grid,
    Details,
    InitManga { selected_details_dir_entry_i: usize },
    Manga,
    RescaleGrid,
    RescaleDetails,
    Restart
}

#[derive(Default, Deserialize, PartialEq)]
enum Watching {
    Movie,
    #[default]
    TV,
    Words
}

trait AsView<'a, U> {
    fn as_view(&'a mut self) -> U;
}

trait CheckReify<'a, const N: usize> {
    fn check_reify(&'a mut self, ui: &mut egui::Ui, responses: &Arr<egui::Response, N>);
}

trait ClearTextEdits {
    fn clear_text_edits(&mut self);
}
impl ClearTextEdits for String {
    fn clear_text_edits(&mut self) {
        self.clear();
    }
}

trait FieldVisitor<T> {
    fn visit(&mut self, field: &mut T);
}

trait GenerationIdCheckExt {
    fn check(&self, signal_ready: Option<&PollGroup>) -> ResVar<()>;
}

trait IsHinting {
    fn is_hinting(&self) -> bool;
}

trait MutexExt<T: ?Sized> {
    fn lock_scope<F, U>(&self, f: F) -> U where
        F: FnOnce(MutexGuard<T>) -> U;
}
impl<T> MutexExt<T> for Mutex<T> {
    fn lock_scope<F, U>(&self, f: F) -> U where
        F: FnOnce(MutexGuard<T>) -> U
    {
        let guard = self.lock();

        f(guard)
    }
}

trait Reify<'a> {
    fn reify(&'a mut self, ui: &mut egui::Ui, id: egui::Id);
}
impl<'a, T> Reify<'a> for T where
    T: AsView<'a, TextEditBufsView<'a>>
{
    fn reify(&'a mut self, ui: &mut egui::Ui, id: egui::Id) {
        let view = self.as_view();

        view.edit.push_str(view.display);

        // Move cursor to end
        let mut text_edit_state = egui::TextEdit::load_state(ui, id).unwrap();
        let cursor_pos = egui::text::CCursor::new(view.edit.chars().count());
        text_edit_state.cursor.set_char_range(Some(egui::text::CCursorRange::one(cursor_pos)));
        text_edit_state.store(ui, id);
    }
}

trait ResponseCount {
    const RESPONSE_COUNT: usize;
}

trait RwLockExt<T: ?Sized> {
    fn write_scope<F, U>(&self, f: F) -> U where
        F: FnOnce(RwLockWriteGuard<T>) -> U;
}
impl<T> RwLockExt<T> for RwLock<T> {
    fn write_scope<F, U>(&self, f: F) -> U where
        F: FnOnce(RwLockWriteGuard<T>) -> U
    {
        let guard = self.write();

        f(guard)
    }
}

trait WaitGroupExt {
    fn signal(&mut self);
    fn wait(self);
}
impl WaitGroupExt for Option<WaitGroup> {
    fn signal(&mut self) {
        self.take();
    }

    fn wait(self) {
        if let Some(wait_group) = self {
            wait_group.wait();
        }
    }
}

fn add_enum_radios<T>(ui: &mut egui::Ui, target: &mut T) where
    T: IntoEnumIterator + Label + PartialEq
{
    for var in T::iter() {
        if ui.radio(*target == var, var.as_str()).clicked() {
            *target = var;
        }
    }
}

fn add_pseudo_heading(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>) {
    ui.horizontal(|ui| {
        ui.label(text);
        ui.centered_and_justified(|ui| ui.add(egui::Separator::default().horizontal()))
    });
}

fn try_add_image(ui: &mut egui::Ui, image_state: &mut ImageState, text: &str, poll_ready: &PollGroup, animation: Option<&mut AnimationInfo>) -> egui::Response {
    match image_state {
        ImageState::Ready { tex_id, extent } if poll_ready.is_ready() => {
            if let Some(animation) = animation {
                let opacity = animation.get_opacity_forward(ui);
                ui.set_opacity(opacity);
            }

            let tex = egui::load::SizedTexture::new(*tex_id, *extent);
            let image = egui::Image::new(tex).sense(egui::Sense::click());

            match extent.orientation() {
                Orientation::Tall => ui.add(image),
                Orientation::Wide => ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| ui.add(image)).inner
            }
        },
        ImageState::Failed => alloc_paint_text_centered_margin(ui, text),
        _ => alloc_paint_text_centered_margin(ui, "...")
    }
}

fn try_add_image_manga(ui: &mut egui::Ui, image_state: &mut ImageStateManga, rect: egui::Rect, tint: egui::Rgba) -> Option<egui::Response> {
    match image_state {
        ImageStateManga::Ready { tex_id, extent } => {
            let tex = egui::load::SizedTexture::new(*tex_id, *extent);
            let tint: egui::Color32 = tint.into();
            let image = egui::Image::new(tex).sense(egui::Sense::click()).tint(tint);

            let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Center)));

            Some(ui.add(image))
        },
        ImageStateManga::Failed => {
            paint_text_centered(ui, "Failed to load page", rect);

            None
        },
        _ => None
    }
}

fn alloc_paint_text_centered_margin(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let (space_id, space_rect) = ui.allocate_space(ui.available_size());
    let space_resp = ui.interact(space_rect, space_id, egui::Sense::click());
    let text_rect = space_rect.shrink(15.);

    paint_text_centered(ui, text, text_rect);

    space_resp
}

fn paint_text_centered(ui: &mut egui::Ui, text: &str, rect: egui::Rect) {
    let mut layout_job = egui::text::LayoutJob {
        wrap: egui::text::TextWrapping {
            max_width: rect.width(),
            ..default!()
        },
        ..default!()
    };
    let font_id = ui.style().text_styles.get(&egui::TextStyle::Body).unwrap().clone();
    let text_color = ui.visuals().text_color();
    layout_job.append(text, 0., egui::TextFormat::simple(font_id, text_color));

    let galley = ui.painter().layout_job(layout_job);
    let galley_pos = egui::Align2::CENTER_CENTER.align_size_within_rect(galley.size(), rect).min;
    ui.painter().galley(galley_pos, galley, text_color);
}

#[hotpath::measure]
fn alloc_texture(wgpu: &egui_wgpu::RenderState, width: u32, height: u32, render_attachment: bool) -> (wgpu::Texture, wgpu::TextureView) {
    let egui_wgpu::RenderState { device, .. } = wgpu;

    let usage = wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING;
    let usage = if render_attachment { usage | wgpu::TextureUsages::RENDER_ATTACHMENT } else { usage };
    let tex_desc = wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage,
        view_formats: &[wgpu::TextureFormat::Rgba8UnormSrgb],
        texture_binding_view_dimension: None
    };
    let tex = device.create_texture(&tex_desc);
    let tex_view = tex.create_view(&default!());

    (tex, tex_view)
}

fn alloc_clear_texture(wgpu: &egui_wgpu::RenderState, image: &image::RgbaImage) -> (wgpu::Texture, egui::TextureId) {
    let (width, height) = image.dimensions();

    let (tex, tex_view) = alloc_texture(wgpu, width, height, true);
    let tex_id = register_native_texture(wgpu, &tex_view);
    clear_texture(wgpu, tex_view);

    (tex, tex_id)
}

fn alloc_write_texture(wgpu: &egui_wgpu::RenderState, image: &image::RgbaImage) -> (wgpu::Texture, egui::TextureId) {
    let (width, height) = image.dimensions();

    let (tex, tex_view) = alloc_texture(wgpu, width, height, false);
    let tex_id = register_native_texture(wgpu, &tex_view);
    write_texture(wgpu, &tex, image, 0, height as usize);

    (tex, tex_id)
}

#[hotpath::measure]
fn clear_texture(wgpu: &egui_wgpu::RenderState, tex_view: wgpu::TextureView) {
    let render_pass_descriptor = wgpu::RenderPassDescriptor {
        label: None,
        color_attachments: &[
            Some(wgpu::RenderPassColorAttachment {
                view: &tex_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store
                }
            })
        ],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None
    };

    let mut encoder = wgpu.device.create_command_encoder(&default!());
    encoder.begin_render_pass(&render_pass_descriptor);
    let command_buffer = encoder.finish();

    wgpu.queue.submit([command_buffer]);
}

#[hotpath::measure]
fn register_native_texture(wgpu: &egui_wgpu::RenderState, tex_view: &wgpu::TextureView) -> egui::TextureId {
    let egui_wgpu::RenderState { device, renderer, .. } = wgpu;

    renderer.write().register_native_texture(device, tex_view, wgpu::FilterMode::Nearest)
}

#[hotpath::measure]
fn write_texture(wgpu: &egui_wgpu::RenderState, tex: &wgpu::Texture, image: &image::RgbaImage, offset: usize, row_count: usize) {
    let egui_wgpu::RenderState { queue, .. } = wgpu;

    let row_size = 4 * image.width() as usize;

    let region_coord = wgpu::TexelCopyTextureInfo {
        texture: tex,
        mip_level: 0,
        origin: wgpu::Origin3d { x: 0, y: offset as u32, z: 0 },
        aspect: wgpu::TextureAspect::All
    };
    let region_extent = wgpu::Extent3d {
        width: image.width(),
        height: row_count as u32,
        depth_or_array_layers: 1
    };
    let data_layout = wgpu::TexelCopyBufferLayout {
        offset: offset.mul(row_size) as u64,
        bytes_per_row: Some(row_size as u32),
        rows_per_image: None
    };
    queue.write_texture(region_coord, image.as_raw(), data_layout, region_extent);
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-6 {
        return 1.0
    }

    let pi_x = PI * x;

    pi_x.sin() / pi_x
}

fn blackman(x: f64) -> f64 {
    let t = x.abs();

    if t >= BLACKMAN_SUPPORT {
        return 0.0
    }

    let pi_t = PI * t;
    let window = 0.42 +
        0.5 * (pi_t / BLACKMAN_SUPPORT).cos() +
        0.08 * (2.0 * pi_t / BLACKMAN_SUPPORT).cos();

    sinc(t) * window
}

#[cfg(feature = "quick")]
fn blackman_filter() -> resize::Filter {
    resize::Filter::new(
        Box::new(|x: f32| -> f32 {
            blackman(f64::from(x)) as f32
        }),
        BLACKMAN_SUPPORT as f32
    )
}

fn blackman_filter_fir() -> fir::Filter {
    fir::Filter::new("Blackman", blackman, BLACKMAN_SUPPORT).unwrap()
}

fn create_sampler_render_pipeline(device: &wgpu::Device, bind_group_layout: &wgpu::BindGroupLayout, shader_module: &wgpu::ShaderModule) -> wgpu::RenderPipeline {
    use wgpu::*;

    let pipeline_layout_desc = PipelineLayoutDescriptor {
        bind_group_layouts: &[Some(bind_group_layout)],
        immediate_size: IMMEDIATE_SIZE,
        ..default!()
    };
    let pipeline_layout = device.create_pipeline_layout(&pipeline_layout_desc);

    let vertex_state = VertexState {
        module: shader_module,
        entry_point: Some("vertex_main"),
        compilation_options: default!(),
        buffers: default!()
    };
    let color_target_state = ColorTargetState {
        format: TextureFormat::Rgba8UnormSrgb,
        blend: None,
        write_mask: ColorWrites::ALL
    };
    let fragment_state = FragmentState {
        module: shader_module,
        entry_point: Some("fragment_main"),
        compilation_options: PipelineCompilationOptions {
            constants: &[("0", GpuFilter::Bilinear as u32 as f64)],
            zero_initialize_workgroup_memory: default!()
        },
        targets: &[Some(color_target_state)]
    };

    let render_pipeline_desc = RenderPipelineDescriptor {
        label: None,
        layout: Some(&pipeline_layout),
        vertex: vertex_state,
        primitive: default!(), // Right hand coords - WGSL clip space +Y points up
        depth_stencil: None,
        multisample: default!(),
        fragment: Some(fragment_state),
        multiview_mask: None,
        cache: None
    };

    device.create_render_pipeline(&render_pipeline_desc)
}

fn create_blackman_render_pipelines(device: &wgpu::Device, bind_group_layout: &wgpu::BindGroupLayout, shader_module: &wgpu::ShaderModule) -> (wgpu::RenderPipeline, wgpu::RenderPipeline) {
    use wgpu::*;

    let pipeline_layout_desc = PipelineLayoutDescriptor {
        bind_group_layouts: &[Some(bind_group_layout)],
        immediate_size: IMMEDIATE_SIZE,
        ..default!()
    };
    let pipeline_layout = device.create_pipeline_layout(&pipeline_layout_desc);

    let vertex_state = VertexState {
        module: shader_module,
        entry_point: Some("vertex_main"),
        compilation_options: default!(),
        buffers: default!()
    };
    let color_target_state0 = ColorTargetState {
        format: TextureFormat::Rgba8Unorm,
        blend: None,
        write_mask: ColorWrites::ALL
    };
    let color_target_state1 = ColorTargetState {
        format: TextureFormat::Rgba8UnormSrgb,
        blend: None,
        write_mask: ColorWrites::ALL
    };
    let fragment_state0 = FragmentState {
        module: shader_module,
        entry_point: Some("fragment_main"),
        compilation_options: PipelineCompilationOptions {
            constants: &[("0", GpuFilter::Blackman3 as u32 as f64)],
            zero_initialize_workgroup_memory: default!()
        },
        targets: &[Some(color_target_state0)]
    };
    let fragment_state1 = FragmentState {
        module: shader_module,
        entry_point: Some("fragment_main"),
        compilation_options: PipelineCompilationOptions {
            constants: &[("0", GpuFilter::Blackman3 as u32 as f64)],
            zero_initialize_workgroup_memory: default!()
        },
        targets: &[Some(color_target_state1)]
    };

    let render_pipeline0_desc = RenderPipelineDescriptor {
        label: None,
        layout: Some(&pipeline_layout),
        vertex: vertex_state.clone(),
        primitive: default!(),
        depth_stencil: None,
        multisample: default!(),
        fragment: Some(fragment_state0),
        multiview_mask: None,
        cache: None
    };
    let render_pipeline1_desc = RenderPipelineDescriptor {
        label: None,
        layout: Some(&pipeline_layout),
        vertex: vertex_state,
        primitive: default!(),
        depth_stencil: None,
        multisample: default!(),
        fragment: Some(fragment_state1),
        multiview_mask: None,
        cache: None
    };
    let render_pipeline0 = device.create_render_pipeline(&render_pipeline0_desc);
    let render_pipeline1 = device.create_render_pipeline(&render_pipeline1_desc);

    (render_pipeline0, render_pipeline1)
}

fn demeter(ctx: egui::Context, wgpu: egui_wgpu::RenderState, port: mpmc::Receiver<ImageBufInfo>, ship: mpmc::Sender<PartialTex>, chunk_size: usize) {
    for ImageBufInfo { image, stage, index: view_i, cancel, tex_ready } in port.iter() {
        hotpath::measure_block!(formatcp!("{}::demeter", module_path!()), {
            let image_size = image.as_raw().len();
            let row_size = 4 * image.width() as usize;
            let chunk_row_count = chunk_size.div(row_size).max(1);

            if image_size < chunk_size {
                let offset = image.height() as usize;
                let (tex, tex_id) = alloc_write_texture(&wgpu, &image);

                ship.send(PartialTex { tex, tex_id, captive: Some((image, tex_ready)), stage, index: view_i, cancel, offset, row_size, chunk_row_count }).unwrap();
            } else {
                let (tex, tex_id) = alloc_clear_texture(&wgpu, &image);

                ship.send(PartialTex { tex, tex_id, captive: Some((image, tex_ready)), stage, index: view_i, cancel, offset: 0, row_size, chunk_row_count }).unwrap();
            }
        });

        ctx.request_repaint();
    }
}

fn iris_sampler(info: IrisInfo, filter_mode: wgpu::FilterMode) {
    use wgpu::*;

    let IrisInfo { wgpu, tex: src_tex, tex_id, index, cancel, dst_extent, scaler, ship, to_thanatos } = info;
    let egui_wgpu::RenderState { device, queue, .. } = &wgpu;

    let dst_tex_desc = wgpu::TextureDescriptor {
        label: None,
        size: Extent3d {
            width: dst_extent.width as u32,
            height: dst_extent.height as u32,
            depth_or_array_layers: 1
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8UnormSrgb,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING,
        view_formats: &[TextureFormat::Rgba8Unorm],
        texture_binding_view_dimension: None
    };
    let dst_tex = device.create_texture(&dst_tex_desc);

    let src_tex_view_desc = TextureViewDescriptor {
        format: Some(TextureFormat::Rgba8UnormSrgb),
        ..default!()
    };
    let src_tex_view = src_tex.create_view(&src_tex_view_desc);
    let dst_tex_view = dst_tex.create_view(&default!());

    let bind_group_desc = BindGroupDescriptor {
        label: None,
        layout: &scaler.bind_group_layout,
        entries: &[
            BindGroupEntry {
                binding: 0,
                resource: BindingResource::TextureView(&src_tex_view)
            },
            BindGroupEntry {
                binding: 1,
                resource: BindingResource::Sampler(match filter_mode {
                    FilterMode::Nearest => &scaler.nearest_sampler,
                    FilterMode::Linear => &scaler.linear_sampler
                })
            }
        ]
    };
    let bind_group = device.create_bind_group(&bind_group_desc);

    let render_pass_desc = RenderPassDescriptor {
        label: None,
        color_attachments: &[
            Some(RenderPassColorAttachment {
                view: &dst_tex_view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store
                }
            })
        ],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None
    };

    let mut encoder = device.create_command_encoder(&default!());
    {
        let mut render_pass = encoder.begin_render_pass(&render_pass_desc);
        render_pass.set_pipeline(&scaler.sampler_render_pipeline);
        render_pass.set_bind_group(0, &bind_group, default!());
        render_pass.set_immediates(0, &[0; IMMEDIATE_SIZE as usize]); // Else validation complains, even if shader variant doesn't use them
        render_pass.draw(0..3, 0..1);
    }
    let command_buffer = encoder.finish();
    queue.submit([command_buffer]);

    let dst_tex_view_desc = TextureViewDescriptor {
        format: Some(TextureFormat::Rgba8Unorm),
        ..default!()
    };
    let dst_tex_view = dst_tex.create_view(&dst_tex_view_desc);
    let dst_tex_id = register_native_texture(&wgpu, &dst_tex_view);

    ship.send(ScaledTexManga {
        tex_id: dst_tex_id,
        index,
        cancel,
        extent: dst_extent
    })
    .unwrap();

    to_thanatos.send(Soul::TexId(tex_id)).unwrap();
}

fn iris_blackman(info: IrisInfo) {
    use wgpu::*;

    let IrisInfo { wgpu, tex: src_tex, tex_id, index, cancel, dst_extent, scaler, ship, to_thanatos } = info;
    let egui_wgpu::RenderState { device, queue, .. } = &wgpu;

    let dst_tex0_desc = wgpu::TextureDescriptor {
        label: None,
        size: Extent3d {
            width: dst_extent.width as u32,
            height: src_tex.height(),
            depth_or_array_layers: 1
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING,
        view_formats: default!(),
        texture_binding_view_dimension: None
    };
    let dst_tex1_desc = wgpu::TextureDescriptor {
        label: None,
        size: Extent3d {
            width: dst_extent.width as u32,
            height: dst_extent.height as u32,
            depth_or_array_layers: 1
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8UnormSrgb,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING,
        view_formats: &[TextureFormat::Rgba8Unorm],
        texture_binding_view_dimension: None
    };
    let dst_tex0 = device.create_texture(&dst_tex0_desc);
    let dst_tex1 = device.create_texture(&dst_tex1_desc);

    let src_tex_view_desc = TextureViewDescriptor {
        format: Some(TextureFormat::Rgba8UnormSrgb),
        ..default!()
    };
    let src_tex_view = src_tex.create_view(&src_tex_view_desc);
    let dst_tex_view0 = dst_tex0.create_view(&default!());
    let dst_tex_view1 = dst_tex1.create_view(&default!());

    let bind_group0_desc = BindGroupDescriptor {
        label: None,
        layout: &scaler.bind_group_layout,
        entries: &[
            BindGroupEntry {
                binding: 0,
                resource: BindingResource::TextureView(&src_tex_view)
            },
            BindGroupEntry {
                binding: 1,
                resource: BindingResource::Sampler(&scaler.nearest_sampler)
            }
        ]
    };
    let bind_group1_desc = BindGroupDescriptor {
        label: None,
        layout: &scaler.bind_group_layout,
        entries: &[
            BindGroupEntry {
                binding: 0,
                resource: BindingResource::TextureView(&dst_tex_view0)
            },
            BindGroupEntry {
                binding: 1,
                resource: BindingResource::Sampler(&scaler.nearest_sampler)
            }
        ]
    };
    let bind_group0 = device.create_bind_group(&bind_group0_desc);
    let bind_group1 = device.create_bind_group(&bind_group1_desc);

    let render_pass0_desc = RenderPassDescriptor {
        label: None,
        color_attachments: &[
            Some(RenderPassColorAttachment {
                view: &dst_tex_view0,
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store
                }
            })
        ],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None
    };
    let render_pass1_desc = RenderPassDescriptor {
        label: None,
        color_attachments: &[
            Some(RenderPassColorAttachment {
                view: &dst_tex_view1,
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store
                }
            })
        ],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None
    };

    let mut encoder = device.create_command_encoder(&default!());
    {
        let mut render_pass0 = encoder.begin_render_pass(&render_pass0_desc);
        render_pass0.set_pipeline(&scaler.blackman_render_pipeline0);
        render_pass0.set_bind_group(0, &bind_group0, default!());
        let push_constants = PushConstants {
            render_pass_kind: [RenderPassKind::Horizontal as u32, 0],
            src_tex_extent: src_tex.ref_into::<Extent2dF>().into(),
            dst_tex_extent: dst_tex0.ref_into::<Extent2dF>().into()
        };
        render_pass0.set_immediates(0, bytemuck::bytes_of(&push_constants));
        render_pass0.draw(0..3, 0..1);
    }
    {
        let mut render_pass1 = encoder.begin_render_pass(&render_pass1_desc);
        render_pass1.set_pipeline(&scaler.blackman_render_pipeline1);
        render_pass1.set_bind_group(0, &bind_group1, default!());
        let push_constants = PushConstants {
            render_pass_kind: [RenderPassKind::Vertical as u32, 0],
            src_tex_extent: dst_tex0.ref_into::<Extent2dF>().into(),
            dst_tex_extent: dst_tex1.ref_into::<Extent2dF>().into()
        };
        render_pass1.set_immediates(0, bytemuck::bytes_of(&push_constants));
        render_pass1.draw(0..3, 0..1);
    }
    let command_buffer = encoder.finish();
    queue.submit([command_buffer]);

    let dst_tex_view_desc = TextureViewDescriptor {
        format: Some(TextureFormat::Rgba8Unorm),
        ..default!()
    };
    let dst_tex_view = dst_tex1.create_view(&dst_tex_view_desc);
    let dst_tex_id = register_native_texture(&wgpu, &dst_tex_view);

    ship.send(ScaledTexManga {
        tex_id: dst_tex_id,
        index,
        cancel,
        extent: dst_extent
    })
    .unwrap();

    to_thanatos.send(Soul::TexId(tex_id)).unwrap();
}

fn hephaestus(ctx: egui::Context, wgpu: egui_wgpu::RenderState, port: mpmc::Receiver<WriteTex>) {
    let mut captive_ = None;

    for WriteTex { tex, captive, offset, row_count, last_write } in port.iter() {
        hotpath::measure_block!(formatcp!("{}::hephaestus", module_path!()), {
            if captive.is_some() {
                captive_ = captive;
            }

            if let Some((image, tex_ready)) = captive_.as_ref() {
                write_texture(&wgpu, &tex, image, offset, row_count);

                if last_write {
                    if let Some(tex_ready) = tex_ready.as_ref() {
                        tex_ready.signal();
                    }

                    captive_ = None;
                }

                ctx.request_repaint();
            }
        });
    }
}

fn thanatos(wgpu: egui_wgpu::RenderState, port: mpmc::Receiver<Soul>) {
    let egui_wgpu::RenderState { renderer, ..} = wgpu;

    for soul in port.iter() {
        hotpath::measure_block!(formatcp!("{}::thanatos", module_path!()), {
            match soul {
                Soul::RgbaImage(image) => drop(image),
                Soul::TexId(tex_id) => renderer.write().free_texture(&tex_id)
            }
        });
    }
}

fn enter_pressed(ui: &mut egui::Ui) -> bool {
    ui.input(|state| state.key_pressed(egui::Key::Enter))
}

fn exit_button(ui: &mut egui::Ui) {
    if ui.button("Exit").clicked() {
        ui.send_viewport_cmd(egui::ViewportCommand::Close);
    }
}

fn get_dt(ui: &mut egui::Ui, window: &Arc<Window>) -> f32 {
    match ui.requested_repaint_last_pass() {
        true => ui.input(|state| state.unstable_dt),
        false => 1. / get_refresh_rate(window) as f32
    }
}

fn get_pointer_state(ui: &mut egui::Ui) -> PointerState {
    let mut pointer_state = PointerState::default();

    ui.input(|state| {
        for event in state.pointer.pointer_events.iter() {
            if let egui::input_state::PointerEvent::Pressed { button, .. } = event {
                match button {
                    egui::PointerButton::Primary => pointer_state.primary_pressed = true,
                    egui::PointerButton::Secondary => pointer_state.secondary_pressed = true,
                    _ => ()
                }
            }
        }

        pointer_state
    })
}

fn get_pointer_state_manga(ui: &mut egui::Ui) -> PointerStateManga {
    let mut pointer_state = PointerStateManga::default();

    ui.input(|state| {
        pointer_state.hover_pos = state.pointer.hover_pos();
        pointer_state.pointer_moved = state.pointer.delta() != egui::Vec2::ZERO;
        pointer_state.primary_down = state.pointer.primary_down();
        pointer_state.secondary_down = state.pointer.secondary_down();

        for event in state.pointer.pointer_events.iter() {
            match event {
                egui::input_state::PointerEvent::Pressed { button, .. } => match button {
                    egui::PointerButton::Primary => pointer_state.primary_pressed = true,
                    egui::PointerButton::Secondary => pointer_state.secondary_pressed = true,
                    egui::PointerButton::Middle => pointer_state.middle_pressed = true,
                    _ => ()
                },
                egui::input_state::PointerEvent::Released { button, .. } => match button {
                    egui::PointerButton::Secondary => pointer_state.secondary_released = true,
                    egui::PointerButton::Extra2 => pointer_state.extra2_released = true,
                    _ => ()
                }
                _ => ()
            }
        }

        pointer_state
    })
}

fn get_wheel_state(ui: &mut egui::Ui) -> WheelState {
    ui.input(|state| {
        let wheel_delta_raw = {
            let mut acc = 0.;
            for event in state.events.iter() {
                if let egui::Event::MouseWheel { delta, .. } = event {
                    acc += delta.y;
                }
            }

            acc * 40.
        };

        WheelState {
            wheel_delta_raw,
            wheel_delta_smoothed: state.smooth_scroll_delta.y
        }
    })
}

#[hotpath::measure]
fn load_rgba_image(path: &Path) -> ResVar<image::ImageBuffer<image::Rgba<u8>, Vec<u8>>> {
    let image = image::open(path)?;

    Ok(match image {
        image::DynamicImage::ImageRgba8(image) => image,
        _ => image.to_rgba8()
    })
}

#[hotpath::measure]
fn load_rgba_image_scaled(path: &Path) -> ResVar<image::ImageBuffer<image::Rgba<u8>, Vec<u8>>> {
    let mut file = fs::File::open(path)?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;

    let (buf, width, height) = zenwebp::oneshot::decode_rgba(&buf).map_err(|err| err.decompose().0)?;

    Ok(image::RgbaImage::from_vec(width, height, buf).unwrap())
}

#[hotpath::measure]
fn load_rgba_image_manga(archive_path: Arc<PathBuf>, archive_i: usize, image_kind: ImageKind) -> ResVar<image::RgbaImage> {
    let archive = fs::File::open(archive_path.as_path())?;
    let archive = io::BufReader::new(archive);
    let mut archive = zip::ZipArchive::new(archive)?;

    let mut zip_file = archive.by_index(archive_i)?;
    let mut buf = Vec::new();
    zip_file.read_to_end(&mut buf)?;

    let image = match image_kind {
        ImageKind::Jpeg => {
            let reader = io::BufReader::new(io::Cursor::new(buf));
            let opts = zune_jpeg::zune_core::options::DecoderOptions::new_fast()
                .jpeg_set_out_colorspace(zune_jpeg::zune_core::colorspace::ColorSpace::RGBA);
            let mut decoder = zune_jpeg::JpegDecoder::new_with_options(reader, opts);

            let decoded = decoder.decode()?;
            let dimensions = decoder.dimensions().unwrap();

            image::RgbaImage::from_vec(dimensions.0 as u32, dimensions.1 as u32, decoded).unwrap()
        },
        ImageKind::Png => {
            let reader = io::BufReader::new(io::Cursor::new(buf));
            let opts = zune_png::zune_core::options::DecoderOptions::new_fast()
                .png_set_add_alpha_channel(true)
                .png_set_decode_animated(false)
                .png_set_strip_to_8bit(true);
            let mut decoder = zune_png::PngDecoder::new_with_options(reader, opts);

            let decoded = decoder.decode()?;
            let decoded = decoded.u8().unwrap();
            let dimensions = decoder.dimensions().unwrap();
            let width = dimensions.0 as u32;
            let height = dimensions.1 as u32;

            let color_space = decoder.colorspace().unwrap();
            match color_space {
                zune_png::zune_core::colorspace::ColorSpace::RGB => {
                    let rgb_image = image::RgbImage::from_vec(width, height, decoded).unwrap();

                    image::RgbaImage::from_fn(width, height, |x, y| {
                        let pixel = rgb_image.get_pixel(x, y);

                        image::Rgba([pixel[0], pixel[1], pixel[3], 255])
                    })
                },
                zune_png::zune_core::colorspace::ColorSpace::RGBA => image::RgbaImage::from_vec(width, height, decoded).unwrap(),
                zune_png::zune_core::colorspace::ColorSpace::Luma => {
                    let gray_image = image::GrayImage::from_vec(width, height, decoded).unwrap();

                    image::RgbaImage::from_fn(width, height, |x, y| {
                        let pixel = gray_image.get_pixel(x, y);
                        let luma = pixel[0];

                        image::Rgba([luma, luma, luma, 255])
                    })
                }
                zune_png::zune_core::colorspace::ColorSpace::LumaA => {
                    let gray_alpha_image = image::GrayAlphaImage::from_vec(width, height, decoded).unwrap();

                    image::RgbaImage::from_fn(width, height, |x, y| {
                        let pixel = gray_alpha_image.get_pixel(x, y);
                        let luma = pixel[0];
                        let alpha = pixel[1];

                        image::Rgba([luma, luma, luma, alpha])
                    })
                },
                _ => Err(ErrVar::InvalidPngColorSpace { color_space })?
            }
        },
        ImageKind::Webp => {
            let (buf, width, height) = zenwebp::oneshot::decode_rgba(&buf).map_err(|err| err.decompose().0)?;

            image::RgbaImage::from_vec(width, height, buf).unwrap()
        }
    };

    Ok(image)
}

#[cfg(feature = "quick")]
#[hotpath::measure]
fn scale_image_common(image: image::RgbaImage, dst_extent: Extent2dF, _filter: fir::FilterType) -> ResVar<image::RgbaImage> {
    use rgb::FromSlice;

    let mut src_linear = image::Rgba32FImage::new(
        image.width(),
        image.height()
    );
    linear_srgb::default::srgb_u8_to_linear_rgba_slice(&image, &mut src_linear);

    let (src_width, src_height) = image.dimensions();
    let Extent2dU { width: dst_width, height: dst_height } = dst_extent.into();
    let mut tmp_linear = image::Rgba32FImage::new(dst_width, src_height);
    let mut dst_linear = image::Rgba32FImage::new(dst_width, dst_height);

    let mut resizer = resize::new(
        src_width as usize,
        src_height as usize,
        dst_width as usize,
        src_height as usize,
        resize::Pixel::RGBAF32,
        resize::Type::Custom(blackman_filter())
    )?;
    resizer.resize(src_linear.as_rgba(), tmp_linear.as_rgba_mut())?;
    let mut resizer = resize::new(
        dst_width as usize,
        src_height as usize,
        dst_width as usize,
        dst_height as usize,
        resize::Pixel::RGBAF32,
        resize::Type::Custom(blackman_filter())
    )?;
    resizer.resize(tmp_linear.as_rgba(), dst_linear.as_rgba_mut())?;

    let mut srgb = image::RgbaImage::new(
        dst_width,
        dst_height
    );
    linear_srgb::default::linear_to_srgb_u8_rgba_slice(&dst_linear, &mut srgb);

    Ok(srgb)
}

#[cfg(not(feature = "quick"))]
#[hotpath::measure]
fn scale_image_common(image: image::RgbaImage, extent: Extent2dF, filter: fir::FilterType) -> ResVar<image::RgbaImage> {
    WORKER_THREAD_STATE.with_borrow_mut(|ts| {
        let Extent2dU { width: dst_width, height: dst_height } = extent.into();

        // ts.src_linear.resize((image.width() * image.height() * 4) as usize, 0.);
        // let mut src_linear = image::Rgba32FImage::from_vec(
        //     image.width(),
        //     image.height(),
        //     mem::take(&mut ts.src_linear)
        // )
        // .unwrap();
        let mut src_linear = image::Rgba32FImage::new(
            image.width(),
            image.height()
        );
        linear_srgb::default::srgb_u8_to_linear_rgba_slice(&image, &mut src_linear);

        // ts.dst_linear.resize((dst_width * dst_height * 4) as usize, 0.);
        // let mut dst_linear = image::Rgba32FImage::from_vec(
        //     dst_width,
        //     dst_height,
        //     mem::take(&mut ts.dst_linear)
        // )
        // .unwrap();
        let mut dst_linear = image::Rgba32FImage::new(
            dst_width,
            dst_height,
        );

        let res = invoke!(-> ResVar<_> {
            let opts = fir::ResizeOptions { algorithm: fir::ResizeAlg::Convolution(filter), ..default!() };
            ts.resizer.resize(&src_linear, &mut dst_linear, &opts)?;
            ts.resizer.reset_internal_buffers();

            let mut srgb = image::RgbaImage::new(
                dst_width,
                dst_height
            );
            linear_srgb::default::linear_to_srgb_u8_rgba_slice(&dst_linear, &mut srgb);

            Ok(srgb)
        });
        // ts.src_linear = src_linear.into_raw();
        // ts.dst_linear = dst_linear.into_raw();
        let srgb = res?;

        Ok(srgb)
    })
}

fn ferry_base_image(info: FerryBaseImageInfo) -> Res1<()> {
    let FerryBaseImageInfo {
        ctx,
        base_path,
        scaled_path,
        cell_extent,
        stage,
        grid_entry_i,
        ship,
        base_lock,
        base_ready,
        scaled_lock,
        scaled_ready,
        cancel,
        tex_ready,
        error_sx
    } = info;

    let scale_image = || -> Res1<image::RgbaImage> {
        base_ready.wait();

        let base_image = base_lock.lock_scope(|_| {
            cancel.check(tex_ready.as_ref())?;

            load_rgba_image(base_path)
        })?;

        let aspect_ratio_v = base_image.dimensions()
            .into_::<Extent2dF>()
            .aspect_ratio_v();
        let orientation = aspect_ratio_v.into_::<Orientation>();
        let extent = match orientation {
            Orientation::Tall => Extent2dF {
                width: cell_extent.height.div(aspect_ratio_v).round(),
                height: cell_extent.height
            },
            Orientation::Wide => Extent2dF {
                width: cell_extent.width,
                height: cell_extent.width.mul(aspect_ratio_v).round()
            }
        };

        cancel.check(tex_ready.as_ref())?;
        let scaled_image = scale_image_common(base_image, extent, fir::FilterType::Custom(blackman_filter_fir()))?;

        Ok(scaled_image)
    };

    let encode_image = |image: image::RgbaImage| -> Res<()> {
        let image_file = fs::File::create(&scaled_path)?;
        let encoder = image::codecs::webp::WebPEncoder::new_lossless(image_file);
        let (width, height) = image.dimensions();

        scaled_lock.lock_scope(|_| -> ResVar<_> {
            if cancel.check(None).is_err() { return Ok(()) }

            encoder.encode(image.as_raw(), width, height, image::ExtendedColorType::Rgba8)?;

            Ok(())
        })?;

        Ok(())
    };

    let res = match scale_image() {
        Ok(image) => {
            let image_ = image.clone();
            if ship.send(Ok(ImageBufInfo { image: image_, stage, index: grid_entry_i, cancel: cancel.clone(), tex_ready })).is_ok() {
                ctx.request_repaint();
            }

            encode_image(image).unwrap_or_else(|err| {
                let msg = format!("failed to encode image: {}: {}", scaled_path.display(), err);
                send_log_err_msg(&error_sx, msg);
            });

            Ok(())
        },
        Err(err) => {
            match err.var() {
                ErrVar::Cancel => Ok(()),
                _ => {
                    _ = ship.send(Err((stage, grid_entry_i)));

                    Err(err)
                }
            }
        }
    };

    scaled_ready.write_scope(|mut scaled_ready| {
        if cancel.check(None).is_err() { return }

        scaled_ready.signal();
    });

    res
}

fn ferry_image_manga(info: FerryImageMangaInfo) -> Res1<()> {
    let FerryImageMangaInfo {
        ctx,
        archive_path,
        archive_i,
        image_kind,
        view_i,
        scale,
        ship,
        cancel,
        tex_ready
    } = info;

    let inner = || -> Res1<image::RgbaImage> {
        cancel.check(tex_ready.as_ref())?;
        let src_image = load_rgba_image_manga(archive_path, archive_i, image_kind)?;

        let dst_image = if let Some(ScaleImageManga { extent, filter }) = scale {
            cancel.check(tex_ready.as_ref())?;
            scale_image_common(src_image, extent, filter)?
        } else {
            src_image
        };

        Ok(dst_image)
    };

    match inner() {
        Ok(image) => if ship.send(Ok(ImageBufInfo { image, stage: Stage::Manga, index: view_i, cancel, tex_ready })).is_ok() {
            ctx.request_repaint();
        },
        Err(err) => {
            match err.var() {
                ErrVar::Cancel => return Ok(()),
                _ => {
                    _ = ship.send(Err((Stage::Manga, view_i)));

                    return Err(err)
                }
            }
        }
    }

    Ok(())
}

fn ferry_scaled_image(info: FerryScaledImageInfo) -> Res1<()> {
    let FerryScaledImageInfo {
        ctx,
        path,
        stage,
        grid_entry_i,
        ship,
        scaled_lock,
        scaled_ready,
        cancel,
        tex_ready
    } = info;

    let inner = || -> ResVar<image::RgbaImage> {
        scaled_ready.wait();

        let image = scaled_lock.lock_scope(|_| {
            cancel.check(tex_ready.as_ref())?;

            load_rgba_image_scaled(&path)
        })?;

        Ok(image)
    };

    match inner() {
        Ok(image) => if ship.send(Ok(ImageBufInfo { image, stage, index: grid_entry_i, cancel: cancel.clone(), tex_ready })).is_ok() {
            ctx.request_repaint();
        },
        Err(err) => {
            match err {
                ErrVar::Cancel => return Ok(()),
                _ => {
                    _ = ship.send(Err((stage, grid_entry_i)));

                    return Err(ErrVarExt::Path { inner: err, path }.into())
                }
            }
        }
    }

    Ok(())
}

fn ferry_images(info: FerryImagesInfo) {
    fn handle_err<const ID: u32>(error_sx: mpmc::Sender<String>, err: ErrLoc<ID>) {
        let msg = format!("failed to ferry image: {}", err);
        send_log_err_msg(&error_sx, msg);
    }

    let FerryImagesInfo {
        ctx,
        thread_pool,
        image_dirs,
        base_image_kind,
        grid_cell_extent,
        details_cell_extent,
        grid_ship,
        details_ship,
        ferry_image_infos,
        error_sx
    } = info;

    for info in ferry_image_infos {
        let FerryImageInfo {
            image_file_name,
            grid_entry_i,
            op_syncs,
            tex_ready
        } = info;

        let ctx = ctx.clone();
        let thread_pool_1 = thread_pool.clone();
        let base_image_kind = base_image_kind.clone();
        let grid_ship = grid_ship.clone();
        let details_ship = details_ship.clone();
        let error_sx_1 = error_sx.clone();

        thread_pool.enqueue_high(move || {
            invoke!(-> Res<()> {
                let base_image_path = match base_image_kind {
                    BaseImageKind::Picked { path } => path,
                    BaseImageKind::Cached => image_dirs.base.join(image_file_name.as_ref())
                };
                let grid_image_path = image_dirs.grid.join(image_file_name.as_ref()).with_added_extension("webp");
                let details_image_path = image_dirs.details.join(image_file_name.as_ref()).with_added_extension("webp");

                match op_syncs.grid {
                    ImageOpSync::Scale { base_lock, base_ready, scaled_lock, scaled_ready, cancel } => {
                        let ferry_base_image_info = FerryBaseImageInfo {
                            ctx: ctx.clone(),
                            base_path: &base_image_path,
                            scaled_path: grid_image_path,
                            cell_extent: grid_cell_extent,
                            stage: Stage::Grid,
                            grid_entry_i,
                            ship: grid_ship,
                            base_lock,
                            base_ready,
                            scaled_lock,
                            scaled_ready,
                            cancel: &cancel,
                            tex_ready,
                            error_sx: error_sx_1.clone()
                        };
                        ferry_base_image(ferry_base_image_info)?;
                    },
                    ImageOpSync::Load { scaled_lock, scaled_ready, cancel } => {
                        let ferry_scaled_image_info = FerryScaledImageInfo {
                            ctx: ctx.clone(),
                            path: grid_image_path,
                            stage: Stage::Grid,
                            grid_entry_i,
                            ship: grid_ship,
                            scaled_lock,
                            scaled_ready,
                            cancel: &cancel,
                            tex_ready
                        };
                        ferry_scaled_image(ferry_scaled_image_info)?;
                    }
                }

                match op_syncs.details {
                    ImageOpSync::Scale { base_lock, base_ready, scaled_lock, scaled_ready, cancel } => {
                        let error_sx_2 = error_sx_1.clone();
                        let error_sx_3 = error_sx_1.clone();
                        thread_pool_1.enqueue_low(move || {
                            let ferry_base_image_info = FerryBaseImageInfo {
                                ctx,
                                base_path: &base_image_path,
                                scaled_path: details_image_path,
                                cell_extent: details_cell_extent,
                                stage: Stage::Details,
                                grid_entry_i,
                                ship: details_ship,
                                base_lock,
                                base_ready,
                                scaled_lock,
                                scaled_ready,
                                cancel: &cancel,
                                tex_ready: None,
                                error_sx: error_sx_2
                            };
                            ferry_base_image(ferry_base_image_info).unwrap_or_else(|err| handle_err(error_sx_3, err));
                        });
                    },
                    ImageOpSync::Load { scaled_lock, scaled_ready, cancel } => {
                        let error_sx = error_sx_1.clone();
                        thread_pool_1.enqueue_low(move || {
                            let ferry_scaled_image_info = FerryScaledImageInfo {
                                ctx,
                                path: details_image_path,
                                stage: Stage::Details,
                                grid_entry_i,
                                ship: details_ship,
                                scaled_lock,
                                scaled_ready,
                                cancel: &cancel,
                                tex_ready: None
                            };
                            ferry_scaled_image(ferry_scaled_image_info).unwrap_or_else(|err| handle_err(error_sx, err));
                        });
                    }
                }

                Ok(())
            })
            .unwrap_or_else(|err| handle_err(error_sx_1, err));
        });
    }
}

fn ferry_images_manga(info: FerryImagesInfoManga) {
    let FerryImagesInfoManga {
        ctx,
        thread_pool,
        archive_path,
        ship,
        ferry_image_infos,
        error_sx
    } = info;

    for info in ferry_image_infos {
        let ctx = ctx.clone();
        let archive_path = archive_path.clone();
        let ship = ship.clone();
        let error_sx = error_sx.clone();

        thread_pool.enqueue_high(move || {
            invoke!(-> Res<_> {
                let ferry_image_manga_info = FerryImageMangaInfo {
                    ctx,
                    archive_path,
                    archive_i: info.archive_i,
                    image_kind: info.image_kind,
                    view_i: info.view_i,
                    scale: info.scale,
                    ship,
                    cancel: info.cancel,
                    tex_ready: info.tex_ready
                };
                ferry_image_manga(ferry_image_manga_info)?;

                Ok(())
            })
            .unwrap_or_else(|err| {
                let msg = format!("failed to ferry image: {}", err);
                send_log_err_msg(&error_sx, msg);
            });
        });
    }
}

fn fix_background_brush(hnd: Win32WindowHandle) {
    fn make_colorref(r: u8, g: u8, b: u8) -> COLORREF {
        COLORREF(u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16)
    }

    let hwnd = HWND(hnd.hwnd.get() as *mut c_void);
    invoke!(-> Res<_> {
        unsafe {
            let luma = DARK_GRAY.r();
            let new_brush = CreateSolidBrush(make_colorref(luma, luma, luma));
            let res = SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, new_brush.0 as isize);

            if res == 0 { // Either the brush wasn't set previously or the function failed
                let maybe_err = GetLastError();

                let check = GetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND).win32_core_ok()?;
                if check != new_brush.0 as usize {
                    maybe_err.ok()?;
                }
            }

            InvalidateRect(Some(hwnd), None, true).ok()?;
        }

        Ok(())
    })
    .unwrap_or_else(|err| {
        error!("{}: failed to set background brush: {}", module_path!(), err);
    });
}

fn get_default_handler(path: &Path) -> Res<PathBuf> { unsafe {
    let ext = path.get_file_ext()?;
    let ext = concat_string!(".", ext);
    let ext = ext.as_str().to_win_str();

    let mut buffer = [0; MAX_PATH as usize];
    let path_str = PWSTR(buffer.as_mut_ptr());
    let mut path_len = buffer.len() as u32;

    AssocQueryStringW(ASSOCF_INIT_DEFAULTTOSTAR, ASSOCSTR_EXECUTABLE, *ext, None, Some(path_str), &mut path_len).ok()?;

    let path_str = String::from_utf16(&buffer[..path_len as usize - 1])?;

    Ok(PathBuf::from(path_str))
} }

fn get_font_id(ui: &mut egui::Ui, text_style: egui::TextStyle) -> egui::FontId {
    text_style.resolve(ui.style())
}

fn get_image_info_mut(images: &mut IndexMap<Arc<str>, ImageInfo>, image_i: Option<usize>) -> Option<&mut ImageInfo> {
    let (_, image_states) = image_i.and_then(|image_i| images.get_index_mut(image_i)).unzip();

    image_states
}

fn get_image_info_from_grid_entry_mut<'a>(images: &'a mut IndexMap<Arc<str>, ImageInfo>, grid_entries: &[GridEntryInfo], grid_entry_i: usize) -> Option<&'a mut ImageInfo> {
    let (_, image_states) = grid_entries.get(grid_entry_i)
        .and_then(|grid_entry_info| grid_entry_info.image_i)
        .and_then(|image_i| images.get_index_mut(image_i))
        .unzip();

    image_states
}

fn get_refresh_rate(window: &Arc<Window>) -> u32 {
    let monitor = window.current_monitor().unwrap();

    monitor.refresh_rate_millihertz().unwrap() / 1000
}

fn get_text_color(ui: &mut egui::Ui) -> egui::Color32 {
    ui.visuals().text_color()
}

fn init_grid_entries(grid_entries: &mut Vec<GridEntryInfo>, cache: &mut Cache, images: &mut IndexMap<Arc<str>, ImageInfo>, missing_base_images: &mut Vec<Arc<str>>) {
    let grid_entry_info_iter = cache.library.iter()
        .map(|dir| dir.read_dir())
        .filter_map(|read_dir| match read_dir {
            Ok(read_dir) => Some(read_dir),
            Err(err) => {
                error!("{}: failed to read dir: {}", module_path!(), err);

                None
            }
        })
        .flatten()
        .filter_map(|dir_entry| {
            dir_entry.map_err(into!()).and_then(|dir_entry| -> Res<_> {
                let path = dir_entry.path();

                if let Some(ext) = path.extension() && ext == "ini" {
                    return Ok(None)
                }

                let stem = Rc::from(path.get_file_stem()?);
                let file_kind = path.get_file_kind()?;

                let try_get_image_i = |images: &mut IndexMap<Arc<str>, ImageInfo>| {
                    for ext in IMAGE_EXTS {
                        let attempt = concat_string!(stem, ".", ext);

                        if let Some((image_i, _, states)) = images.get_full_mut(attempt.as_str()) {
                            states.ref_count += 1;

                            return Some(image_i)
                        }
                    }

                    None
                };

                let grid_entry_info = match cache.entries.get_mut(&path) {
                    Some(cache_entry_info) => {
                        let sort_name = cache_entry_info.sort_name.clone();
                        let image_i = cache_entry_info.image_i
                            .and_then(|cache_image_i| cache.images.get_index(cache_image_i))
                            .and_then(|image_file_name| images.get_full_mut(image_file_name.as_ref())
                                .tap_none(|| missing_base_images.push(image_file_name.clone())))
                            .map(|(image_i, _, image_info)| {
                                if cache_entry_info.should_scale.grid {
                                    image_info.states.grid = ImageState::ShouldScale;
                                }
                                if cache_entry_info.should_scale.details {
                                    image_info.states.details = ImageState::ShouldScale;
                                }
                                image_info.ref_count += 1;

                                image_i
                            });
                        let bookmark = cache_entry_info.bookmark;
                        let preset = cache_entry_info.preset;

                        GridEntryInfo { path, stem, sort_name, file_kind, image_i, bookmark, preset }
                    },
                    None => { // This entry is new. If a base image exists, scale and cache it
                        let sort_name = None;
                        let image_i = try_get_image_i(images);
                        let bookmark = None;
                        let preset = None;

                        if let Some(image_info) = get_image_info_mut(images, image_i) {
                            image_info.states.grid = ImageState::ShouldScale;
                            image_info.states.details = ImageState::ShouldScale;
                        }

                        GridEntryInfo { path, stem, sort_name, file_kind, image_i, bookmark, preset }
                    }
                };

                Ok(Some(grid_entry_info))
            })
            .unwrap_or_else(|err| {
                error!("{}: failed to read dir entry: {}", module_path!(), err);

                None
            })
        });

    grid_entries.clear();
    grid_entries.extend(grid_entry_info_iter);
}

fn init_residence(max_cell_count: usize, central_size: egui::Vec2, grid_cell_size: egui::Vec2, grid_cell_space: egui::Vec2, lookahead: usize) -> Residence {
    let available_row_cell_count = (central_size.x - grid_cell_size.x).div(grid_cell_space.x).ceil() as usize;
    let available_col_cell_count = central_size.y.div(grid_cell_space.y).ceil() as usize;
    let visible_cell_count = (available_row_cell_count * available_col_cell_count).min(max_cell_count);

    let resident_cell_count = (visible_cell_count + lookahead * available_row_cell_count).min(max_cell_count);
    let residence = 0..resident_cell_count;

    residence
}

fn make_galley(ui: &mut egui::Ui, text: String, text_style: egui::TextStyle) -> Arc<egui::Galley> {
    let font_id = get_font_id(ui, text_style);
    let text_color = get_text_color(ui);

    ui.painter().layout_no_wrap(text, font_id, text_color)
}

fn menu_style(style: &mut egui::Style) {
    style.visuals.widgets.active.bg_stroke = egui::Stroke::NONE;
    style.visuals.widgets.open.bg_stroke = egui::Stroke::NONE;
    style.visuals.widgets.hovered.bg_stroke = egui::Stroke::NONE;
    style.visuals.widgets.inactive.weak_bg_fill = egui::Color32::TRANSPARENT;
    style.visuals.widgets.inactive.bg_stroke = egui::Stroke::NONE;
}

fn open_media(path: PathBuf, file_kind: FileKind, maintain_sample_rate: bool, override_glsl_shaders: bool, discord_activity_info: Option<DiscordActivityInfo>, discord_display_kind: DiscordDisplayKind, error_sx: mpmc::Sender<String>) {
    thread::spawn(move || {
        invoke!(-> Res<_> {
            let ipc_client = discord_activity_info.as_ref().map(|activity_info| -> Res<_> {
                let mut ipc_client = DiscordIpcClient::new(activity_info.app_id.as_str());

                discord::begin(&mut ipc_client, &activity_info.as_view(), discord_display_kind)?;

                Ok(ipc_client)
            })
            .transpose()?;

            match file_kind {
                FileKind::Vid => video::launch_mpv(&path, maintain_sample_rate.into(), override_glsl_shaders)?,
                _ => {
                    let handler = get_default_handler(&path)?;

                    let mut command = Command::new(handler);
                    command.arg(path);

                    output_command(&mut command)?;
                }
            }

            if let Some(mut ipc_client) = ipc_client {
                ipc_client.clear_activity()?;
                ipc_client.close()?;
            }

            Ok(())
        })
        .unwrap_or_else(|err| {
            let msg = format!("failure handling media: {}", err);
            send_log_err_msg(&error_sx, msg);
        });
    });
}

fn populate_grid_view(view: &mut Vec<usize>, entries: &[GridEntryInfo], set: &BTreeSet<usize>) {
    view.clear();
    view.extend(set.iter().copied());
    sort_grid_view(view, entries);
}

fn reap_tex(image_info: &mut ImageInfo, to_thanatos: &mpmc::Sender<Soul>) {
    image_info.pipelines.incr_ferry();
    image_info.syncs.signal_ferry();

    let new_image_states = ImageStates {
        grid: match image_info.states.grid {
            ImageState::Ready { .. } => ImageState::None,
            _ => mem::take(&mut image_info.states.grid)
        },
        details: match image_info.states.details {
            ImageState::Ready { .. } => ImageState::None,
            _ => mem::take(&mut image_info.states.details)
        }
    };
    let old_image_states = mem::replace(&mut image_info.states, new_image_states);

    for image_state in old_image_states {
        if let ImageState::Ready { tex_id, .. } = image_state {
            to_thanatos.send(Soul::TexId(tex_id)).unwrap();
        }
    }
}

fn replace_dir_entries(entries: &mut Vec<DirEntryInfo>, dir: &Path) {
    invoke!(-> ResVar<_> {
        entries.clear();

        let read_dir = dir.read_dir()?;
        for dir_entry in read_dir {
            dir_entry.map_err(into!()).and_then(|dir_entry| -> Res<_> {
                let path = dir_entry.path();
                let stem = path.get_file_stem()?.to_string();
                let file_kind = path.get_file_kind()?;

                entries.push(DirEntryInfo { path, stem, file_kind });

                Ok(())
            })
            .unwrap_or_else(|err| error!("{}: failed to read dir entry: dir: {}: {}", module_path!(), dir.display(), err));
        }

        Ok(())
    })
    .unwrap_or_else(|err| error!("{}: failed to read dir: {}: {}", module_path!(), dir.display(), err));
}

fn send_log_err_msg(error_sx: &mpmc::Sender<String>, msg: String) {
    error!("{}: {}", module_path!(), msg);
    error_sx.send(msg).unwrap();
}

fn set_separator_stroke(ui: &mut egui::Ui, color: impl Into<egui::Color32>) {
    ui.style_mut().visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1., color);
}

fn sort_grid_view(view: &mut [usize], entries: &[GridEntryInfo]) {
    view.sort_unstable_by(|a, b| {
        let entry_a = &entries[*a];
        let entry_b = &entries[*b];
        let name_a = entry_a.sort_name.as_deref().unwrap_or(entry_a.stem.as_ref());
        let name_b = entry_b.sort_name.as_deref().unwrap_or(entry_b.stem.as_ref());

        name_a.cmp(name_b)
    });
}

fn stroke_rect(ui: &mut egui::Ui, rect: egui::Rect, clip_rect: Option<egui::Rect>) {
    let mut painter = ui.layer_painter(ui.layer_id());
    if let Some(clip_rect) = clip_rect {
        painter.set_clip_rect(clip_rect);
    }
    painter.rect_stroke(rect, 0.0, CELL_STROKE, egui::StrokeKind::Outside);
}

fn to_discord_asset_name(s: impl AsRef<str>) -> String {
    s.as_ref().chars()
        .map(|c| {
            let c = c.to_ascii_lowercase();

            match c {
                '\'' | '.' | ' ' => '_',
                _ => c
            }
        })
        .collect()
}

fn user_requested(ui: &mut egui::Ui, request: Request) -> bool {
    ui.ctx().input(|state|
        match request {
            Request::ClearSelection => state.modifiers.ctrl && state.key_released(egui::Key::D),
            Request::GoBack => state.pointer.button_released(egui::PointerButton::Extra1) || state.key_released(egui::Key::Escape),
            #[cfg(feature = "dev")]
            Request::OpenDevWin => state.key_pressed(egui::Key::Backtick)
        }
    )
}

struct Info {
    msg: String,
    resized_viewport: bool
}
impl eframe::App for Info {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if !self.resized_viewport {
            let screen_size = ui.input(|state| state.viewport().monitor_size).unwrap();
            let win_size = screen_size.div(2.0).yx();

            let content_size = egui::CentralPanel::default()
                .show(ui, |ui: &mut egui::Ui| {
                    ui.set_max_width(win_size.x);

                    Self::central_panel(self, ui)
                })
                .inner;

            let win_size = win_size.min(content_size) + egui::Vec2::splat(2.0 * DEFAULT_FRAME_INNER_MARGIN);
            let win_pos = egui::pos2(
                (screen_size.x - win_size.x) / 2.0,
                (screen_size.y - win_size.y).div(2.0).max(0.0)
            );

            ui.send_viewport_cmd(egui::ViewportCommand::InnerSize(win_size));
            ui.send_viewport_cmd(egui::ViewportCommand::OuterPosition(win_pos));
            ui.send_viewport_cmd(egui::ViewportCommand::Focus);

            self.resized_viewport = true;
        }

        egui::CentralPanel::default()
            .show(ui, |ui: &mut egui::Ui| Self::central_panel(self, ui));
    }
}
impl Info {
    fn new(msg: String) -> Self {
        Self {
            msg,
            resized_viewport: false
        }
    }

    fn central_panel(&mut self, ui: &mut egui::Ui) -> egui::Vec2 {
        egui::ScrollArea::new([false, true])
            .auto_shrink(false)
            .show(ui, |ui| ui.label(&self.msg))
            .content_size
    }
}

struct MediaBrowserInfo<'a> {
    ctx: &'a egui::Context,
    wgpu: &'a egui_wgpu::RenderState,
    window: Arc<Window>,
    window_inner_extent: Extent2dF,
    image_dirs: &'static mut ImageDirs,
    cache_path: PathBuf,
    cache: Cache
}

#[derive(FieldVisit)]
struct MediaBrowser<'a> {
    wgpu: egui_wgpu::RenderState,
    thread_pool: Arc<ThreadPool>,
    window: Arc<Window>,
    enable_decorations: bool,
    enable_fullscreen: bool,
    forgot_window_placement: bool,
    center_window: bool,
    window_inner_extent: Extent2dF,
    window_windowed_inner_extent: Option<Extent2dF>,
    #[field_visit = "visit_common_context_menu_text_edits"]
    window_inner_extent_text: Extent2dText, // 'Viewport'
    viewport_focused: bool,
    reactive_mode: ReactiveMode,
    swapchain_kind: SwapchainKind,
    image_dirs: &'static ImageDirs,
    images: IndexMap<Arc<str>, ImageInfo>,
    cache_path: PathBuf,
    cache: Cache,
    selected_library_entries: HashSet<usize>,
    missing_base_images: Vec<Arc<str>>,
    frame: egui::Frame,
    central_rect: egui::Rect,
    view_kind: ViewKind,
    grid_entries: Vec<GridEntryInfo>,
    grid_entry_i: usize,
    grid_entries_selection: HashSet<usize>,
    grid_entries_selection_kind: Option<SelectionKind>,
    grid_background_context_menu_is_open: bool,
    grid_cell_size: egui::Vec2,
    #[field_visit = "visit_common_context_menu_text_edits"]
    grid_cell_extent_text: Extent2dText, // 'Image'
    grid_cell_space: egui::Vec2,
    grid_cell_strokes: Vec<egui::Rect>,
    grid_cell_context_menu_is_open: Option<egui::Id>,
    grid_cell_tags_menu_multi_selection: HashSet<Rc<str>>,
    grid_scroll_offset: f32,
    /// Indices into [`grid_entries`]
    grid_view: Vec<usize>,
    grid_view_i: usize,
    grid_view_pending_op: Option<GridViewOp>,
    lookahead: usize,
    #[field_visit = "visit_common_context_menu_text_edits"]
    lookahead_text: TextEditBufs,
    proximity: usize,
    #[field_visit = "visit_common_context_menu_text_edits"]
    proximity_text: TextEditBufs,
    #[field_visit = "visit_common_context_menu_text_edits"]
    animation: AnimationInfo,
    residence: Range<usize>,
    stream: Stream,
    #[field_visit = "visit_grid_cell_context_menu_text_edits"]
    sort_name_edit: String,
    #[field_visit = "visit_grid_cell_context_menu_text_edits"]
    new_tag_edit: String,
    /// Sets of indices into [`grid_entries`]
    tags: BTreeMap<Rc<str>, BTreeSet<usize>>,
    active_tag: Option<Rc<str>>,
    tag_win_should_open: bool,
    tag_win_button_menu_is_open: bool,
    tag_win_button_pending_tag_op: Option<PendingTagOp>,
    tag_win_rename_edit: String,
    tag_win_time_stamp: Option<Instant>,
    tag_win_cursor_checked: bool,
    details_grid_entry_i: usize,
    details_dir_entries: Vec<DirEntryInfo>,
    details_cell_size: egui::Vec2,
    #[field_visit = "visit_common_context_menu_text_edits"]
    details_cell_size_text: Extent2dText,
    details_hovered_dir_entry_i: usize,
    details_context_menu_is_open: bool,
    details_levels: Vec<PathBuf>,
    scroll_kind: ScrollKind,
    #[field_visit = "visit_common_context_menu_text_edits"]
    ease_in_out_scroller: EaseInOutScroller,
    #[field_visit = "visit_common_context_menu_text_edits"]
    spring_damper_scroller: SpringDamperScroller,
    maintain_sample_rate: bool,
    override_glsl_shaders: bool,
    enable_override_glsl_shaders_checkbox: bool,
    discord_app_ids: DiscordAppIds<'a>,
    discord_enabled: bool,
    discord_watching: Watching,
    #[field_visit = "visit_details_context_menu_text_edits"]
    discord_details_edit: String,
    #[field_visit = "visit_details_context_menu_text_edits"]
    discord_state_edit: String,
    discord_display_kind: DiscordDisplayKind,
    scaler: Arc<Scaler>,
    iris_ship: mpmc::Sender<ScaledTexManga>,
    from_iris: mpmc::Receiver<ScaledTexManga>,
    charon_ship: mpmc::Sender<ImageBufResult>,
    from_charon: mpmc::Receiver<ImageBufResult>,
    to_hephaestus: mpmc::Sender<WriteTex>,
    to_demeter: mpmc::Sender<ImageBufInfo>,
    from_demeter: mpmc::Receiver<PartialTex>,
    to_thanatos: mpmc::Sender<Soul>,
    partial_tex_stash: VecDeque<PartialTex>,
    to_demeter_stash: VecDeque<ImageBufInfo>,
    chunk_size: usize,
    poll_ready: PollGroup,
    manga: Manga,
    open_error_win: bool,
    error_sx: mpmc::Sender<String>,
    error_rx: mpmc::Receiver<String>,
    error_msg: String,
    frame_count: usize,
    #[cfg(feature = "dev")]
    dev: dev::Dev
}
impl eframe::App for MediaBrowser<'_> {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        DARK_GRAY.to_normalized_gamma_f32()
    }

    #[hotpath::measure]
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        ui.input(|state| {
            let viewport = state.viewport();

            let screen_extent = viewport.monitor_size.unwrap();
            let window_outer_rect = viewport.outer_rect.unwrap();
            let window_inner_rect = viewport.inner_rect.unwrap();
            let enable_fullscreen = viewport.fullscreen.unwrap_or(false);

            if !enable_fullscreen {
                let screen_center = screen_extent / 2.;
                let window_outer_center = window_outer_rect.center();
                let delta = window_outer_center.distance(screen_center.to_pos2());
                if delta > 0.75 {
                    self.center_window = false;
                }
            }

            self.window_inner_extent = window_inner_rect.into();
            self.viewport_focused = viewport.focused.unwrap_or(false);
            self.enable_fullscreen = enable_fullscreen;
        });

        #[cfg(feature = "dev")]
        self.dev_win(ui);

        egui::CentralPanel::default()
            .frame(self.frame)
            .show(ui, |ui: &mut egui::Ui| {
                self.central_rect = ui.available_rect_before_wrap();

                match self.view_kind {
                    ViewKind::Grid => {
                        if user_requested(ui, Request::GoBack) && self.active_tag.is_some() {
                            self.reset_grid_view(ui);
                        }

                        self.central_panel_grid(ui);
                    },
                    ViewKind::Details => {
                        if user_requested(ui, Request::GoBack) && !self.pop_dir() {
                            self.view_kind = ViewKind::Grid;

                            self.central_panel_grid(ui);
                        } else {
                            self.central_panel_details(ui);
                        }
                    },
                    ViewKind::InitManga { selected_details_dir_entry_i } => {
                        if let Err(err) = self.init_manga(ui, selected_details_dir_entry_i) {
                            send_log_err_msg(&self.error_sx, err.to_string());

                            self.view_kind = ViewKind::Details;
                        }
                    }
                    ViewKind::Manga => {
                        if user_requested(ui, Request::GoBack) {
                            self.frame = self.frame.fill(DARK_GRAY);
                            self.grid_entries[self.details_grid_entry_i].preset =
                                self.manga.remember_settings.then(|| self.manga.make_preset());
                            self.manga = mem::take(&mut self.manga).reset();
                            self.view_kind = ViewKind::Details;

                            self.central_panel_details(ui);
                        } else {
                            self.central_panel_manga(ui);
                        }
                    },
                    ViewKind::RescaleDetails => {
                        self.reset_image_states_for_rescale(ui);

                        self.view_kind = ViewKind::Details;
                        self.central_panel_details(ui);
                    },
                    ViewKind::RescaleGrid => {
                        self.reset_image_states_for_rescale(ui);

                        self.view_kind = ViewKind::Grid;
                        self.central_panel_grid(ui);
                    },
                    ViewKind::Restart => {
                        self.reset_image_states_for_restart();

                        // Backup entry tag indices
                        let tags = self.tags.keys().cloned().collect::<Vec<_>>();
                        let mut grid_entry_tag_is = vec![Vec::with_capacity(self.tags.len()); self.grid_entries.len()];
                        for (tag_i, (_, set)) in self.tags.iter().enumerate() {
                            for grid_entry_i in set {
                                grid_entry_tag_is[*grid_entry_i].push(tag_i);
                            }
                        }
                        let mut grid_entry_tag_is = grid_entry_tag_is.into_iter().enumerate()
                            .map(|(grid_entry_i, tag_is)| {
                                (mem::take(&mut self.grid_entries[grid_entry_i].path), tag_is)
                            })
                            .collect::<HashMap<_, _>>();

                        // Reset tag sets - indices are invalid
                        for set in self.tags.values_mut() {
                            set.clear();
                        }

                        self.init_grid_entries();

                        // Refill tag sets with new indices
                        for (grid_entry_i, grid_entry_info) in self.grid_entries.iter().enumerate() {
                            if let Some(tag_is) = grid_entry_tag_is.get_mut(&grid_entry_info.path) {
                                for tag_i in tag_is {
                                    let tag = &tags[*tag_i];
                                    let set = self.tags.get_mut(tag);

                                    if let Some(set) = set {
                                        set.insert(grid_entry_i);
                                    }
                                }
                            }
                        }

                        self.reset_grid_view(ui);

                        self.view_kind = ViewKind::Grid;
                        self.central_panel_grid(ui);
                    }
                }
            });

        if !self.open_error_win &&
            let Ok(msg) = self.error_rx.try_recv()
        {
            self.error_msg = msg;
            self.open_error_win = true;
        }

        self.error_win(ui);

        if self.viewport_focused && (
            self.reactive_mode == ReactiveMode::Off ||
            self.reactive_mode == ReactiveMode::Windowed && self.enable_fullscreen
        ) {
            ui.request_repaint();
        }

        self.frame_count += 1;
    }

    fn on_exit(&mut self) {
        if let ViewKind::Manga = self.view_kind {
            self.grid_entries[self.details_grid_entry_i].preset =
                self.manga.remember_settings.then(|| self.manga.make_preset());
        }

        for image_file_name in self.missing_base_images.drain(..) { // Base images ref'd by cache entries that have been moved or deleted - remove grid/details images from disk
            let paths = [
                self.image_dirs.grid.join(image_file_name.as_ref()).with_added_extension("webp"),
                self.image_dirs.details.join(image_file_name.as_ref()).with_added_extension("webp")
            ];

            for path in paths {
                fs::remove_file(&path).unwrap_or_else(|err| error!("{}: failed to remove image: {}: {}", module_path!(), path.display(), err));
            }
        }

        self.cache.enable_fullscreen = self.enable_fullscreen;
        self.cache.reactive_mode = self.reactive_mode;
        self.cache.swapchain_kind = self.swapchain_kind;
        self.cache.center_window = self.center_window;
        self.cache.enable_decorations = self.enable_decorations;
        self.cache.window_inner_extent = match self.enable_fullscreen {
            true => self.window_windowed_inner_extent,
            false => Some(self.window_inner_extent)
        };
        self.cache.grid_cell_size = self.grid_cell_size;
        self.cache.details_cell_size = self.details_cell_size;
        self.cache.lookahead = self.lookahead;
        self.cache.proximity = self.proximity;
        self.cache.animation = self.animation.ref_into();
        self.cache.scroll_kind = self.scroll_kind;
        self.cache.ease_in_out_scroller = self.ease_in_out_scroller.ref_into();
        self.cache.spring_damper_scroller = self.spring_damper_scroller.ref_into();
        self.cache.manga = MangaCache {
            scroll_kind: self.manga.scroll_kind,
            ease_in_out_scroller: self.manga.ease_in_out_scroller.ref_into(),
            spring_damper_scroller: self.manga.spring_damper_scroller.ref_into(),
            auto_scroller: self.manga.auto_scroller.ref_into()
        };
        self.cache.tags = self.tags.keys().cloned().collect();
        #[cfg(feature = "dev")] {
            self.cache.dev = self.dev.ref_into();
        }

        let mut grid_entry_tags = vec![Vec::with_capacity(self.tags.len()); self.grid_entries.len()];
        for (tag_i, (_, set)) in self.tags.iter().enumerate() {
            for grid_entry_i in set {
                grid_entry_tags[*grid_entry_i].push(tag_i);
            }
        }

        self.cache.entries.clear();
        self.cache.images.clear();

        for (grid_entry_i, info) in mem::take(&mut self.grid_entries).into_iter().enumerate() {
            let (
                image_i,
                should_scale
            ) = match info.image_i {
                Some(image_i) => {
                    let (image_file_name, image_info) = self.images.get_index(image_i).unwrap();

                    (
                        Some(self.cache.images.insert_full(image_file_name.clone()).0),
                        image_info.should_scale()
                    )
                },
                None => (
                    None,
                    ShouldScale::default()
                )
            };

            self.cache.entries.insert(
                info.path,
                CacheEntryInfo {
                    image_i,
                    should_scale,
                    sort_name: info.sort_name,
                    tags: mem::take(&mut grid_entry_tags[grid_entry_i]),
                    bookmark: info.bookmark,
                    preset: info.preset
                }
            );
        }

        let cache_versioned = cache::Versioned {
            version: cache::VERSION,
            cache: &self.cache
        };
        let cache_file = File::options()
            .truncate(true)
            .write(true)
            .open(&self.cache_path)
            .unwrap();
        cache_file.lock().unwrap();

        serde_json::to_writer_pretty(cache_file, &cache_versioned).unwrap();
    }
}
impl MediaBrowser<'_> {
    fn new(info: MediaBrowserInfo) -> Res<Self> {
        let MediaBrowserInfo { ctx, wgpu, window, window_inner_extent, image_dirs, cache_path, mut cache } = info;

        set_current_thread_priority(Priority::AboveNormal)?;

        let config = config::get().read()?;

        let discord_app_ids = config.discord.app_ids.clone();
        let discord_display_kind = config.discord.display_kind;
        let enable_override_glsl_shaders_checkbox = config.mpv.as_ref().is_some_and(|mpv_config| mpv_config.override_glsl_shaders.is_some());

        let (high_priority_sx, high_priority_rx) = mpmc::unbounded();
        let (low_priority_sx, low_priority_rx) = mpmc::unbounded();
        let thread_pool = Arc::new(ThreadPool {
            high_priority: high_priority_sx,
            low_priority: low_priority_sx
        });
        let worker_count = 4.min(thread::available_parallelism()?.get());
        for _ in 0..worker_count {
            let high_priority_rx = high_priority_rx.clone();
            let low_priority_rx = low_priority_rx.clone();

            thread::spawn(move || {
                loop {
                    while let Ok(job) = high_priority_rx.try_recv() {
                        job();
                    }

                    if let Ok(job) = low_priority_rx.try_recv() {
                        job();
                    }

                    crossbeam::channel::select_biased! {
                        recv(high_priority_rx) -> res => if let Ok(job) = res { job(); },
                        recv(low_priority_rx) -> res => if let Ok(job) = res { job(); }
                    }
                }
            });
        }

        let ctx_ = ctx.clone();
        let wgpu_ = wgpu.clone();
        let (to_hephaestus, hephaestus_port) = mpmc::unbounded();
        thread::spawn(move || hephaestus(ctx_, wgpu_, hephaestus_port));

        let ctx_ = ctx.clone();
        let wgpu_ = wgpu.clone();
        let chunk_size = PCIE_TRANSFER_LIMIT_MIBS / get_refresh_rate(&window) as usize * 1024_usize.pow(2);
        let (charon_ship, from_charon) = mpmc::unbounded();
        let (to_demeter, demeter_port) = mpmc::unbounded();
        let (demeter_ship, from_demeter) = mpmc::unbounded();
        thread::spawn(move || demeter(ctx_, wgpu_, demeter_port, demeter_ship, chunk_size));

        let (to_thanatos, thanatos_port) = mpmc::unbounded();
        let wgpu_ = wgpu.clone();
        thread::spawn(move || thanatos(wgpu_, thanatos_port));

        let mut missing_base_images = Vec::new();

        let grid_cell_size = cache.grid_cell_size;
        let details_cell_size = cache.details_cell_size;
        let grid_cell_space = grid_cell_size + GRID_CELL_MARGIN.sum();
        let lookahead = cache.lookahead.max(2);
        let proximity = cache.proximity.clamp(1, lookahead - 1);
        let animation = cache.animation.into();
        let scroll_kind = cache.scroll_kind;
        let scroll_kind_manga = cache.manga.scroll_kind;
        let ease_in_out_scroller = cache.ease_in_out_scroller.into();
        let spring_damper_scroller = cache.spring_damper_scroller.into();

        let ease_in_out_scroller_manga = cache.manga.ease_in_out_scroller.into();
        let spring_damper_scroller_manga = cache.manga.spring_damper_scroller.into();
        let auto_scroller_manga = SpringDamperScroller {
            multiplier: cache.manga.auto_scroller.multiplier,
            angular_frequency: 35.,
            damping_ratio: 0.35,
            ..default!()
        };
        let manga_info = MangaInfo {
            scroll_kind: scroll_kind_manga,
            ease_in_out_scroller: ease_in_out_scroller_manga,
            spring_damper_scroller: spring_damper_scroller_manga,
            auto_scroller: auto_scroller_manga,
            ..default!()
        };
        let manga = Manga::new(manga_info);

        #[cfg(feature = "dev")]
        let dev = cache.dev.into();

        let scaler = Arc::new(Scaler::new(&wgpu.device));
        let (iris_ship, from_iris) = mpmc::unbounded();

        let frame = egui::Frame::central_panel(&ctx.global_style()).inner_margin(
            egui::Margin::symmetric(FRAME_INNER_MARGIN as i8, FRAME_INNER_MARGIN as i8)
        );
        let central_size = egui::vec2(
            window_inner_extent.width.sub(2. * FRAME_INNER_MARGIN).max(0.),
            window_inner_extent.height.sub(2. * FRAME_INNER_MARGIN).max(0.),
        );

        let (error_sx, error_rx) = mpmc::unbounded();
        let error_msg = String::new();

        let mut tags = cache.tags.iter()
            .map(|tag| (tag.clone(), default!())) // Clone these - cache entries need to reference them later
            .collect::<BTreeMap::<Rc<str>, BTreeSet<_>>>();

        let mut images = image_dirs.base.read_dir()?
            .filter_map(|dir_entry| {
                dir_entry.map_err(ErrLoc::from).and_then(|dir_entry| -> Res<_> {
                    let path = dir_entry.path();
                    let file_name = path.get_file_name()?;
                    let file_kind = path.get_file_kind()?;

                    match file_kind {
                        FileKind::Image => Ok(Some((Arc::from(file_name), ImageInfo::default()))),
                        _ => Ok(None)
                    }
                })
                .transpose()
            })
            .collect::<Res<IndexMap::<Arc<str>, ImageInfo>>>()?;

        let mut grid_entries = Vec::new();
        init_grid_entries(&mut grid_entries, &mut cache, &mut images, &mut missing_base_images);

        let mut grid_view = Vec::with_capacity(grid_entries.len());
        grid_view.extend(0..grid_entries.len());
        sort_grid_view(&mut grid_view, &grid_entries);

        let residence = init_residence(grid_view.len(), central_size, grid_cell_size, grid_cell_space, lookahead);
        let (resident_grid_sx, resident_grid_rx) = mpmc::unbounded();
        let ferry_image_infos = grid_view.iter().enumerate()
            .filter_map(|(grid_view_i, &grid_entry_i)| {
                let grid_entry_info = &grid_entries[grid_entry_i];

                // Fill tags
                if let Some(CacheEntryInfo { tags: tag_is, .. }) = cache.entries.get_mut(&grid_entry_info.path) {
                    for tag_i in tag_is {
                        let tag = &cache.tags[*tag_i];
                        let set = tags.get_mut(tag);

                        if let Some(set) = set {
                            set.insert(grid_entry_i);
                        }
                    }
                }

                if let Some(image_i) = grid_entry_info.image_i && grid_view_i < residence.end {
                    let (image_file_name, image_info) = images.get_index_mut(image_i).unwrap();

                    return Some(FerryImageInfo {
                        image_file_name: image_file_name.clone(),
                        grid_entry_i,
                        op_syncs: image_info.get_ferry_op_syncs_with_incr(),
                        tex_ready: None
                    })
                }

                None
            })
            .collect::<Vec<_>>();

        let ferry_images_info = FerryImagesInfo {
            ctx,
            thread_pool: &thread_pool,
            image_dirs,
            base_image_kind: BaseImageKind::Cached,
            grid_cell_extent: grid_cell_size.into(),
            details_cell_extent: details_cell_size.into(),
            grid_ship: resident_grid_sx,
            details_ship: charon_ship.clone(),
            ferry_image_infos,
            error_sx: error_sx.clone()
        };
        ferry_images(ferry_images_info);

        for res in resident_grid_rx.iter() {
            match res {
                Ok(image_info) => {
                    let ImageBufInfo { image, index, .. } = image_info;

                    let (tex, tex_id) = alloc_write_texture(wgpu, &image);
                    to_thanatos.send(Soul::RgbaImage(image)).unwrap();

                    let image_info = get_image_info_from_grid_entry_mut(&mut images, &grid_entries, index).unwrap();
                    image_info.states.grid = ImageState::Ready { tex_id, extent: tex.ref_into() };
                },
                Err((_, index)) => {
                    let image_info = get_image_info_from_grid_entry_mut(&mut images, &grid_entries, index).unwrap();
                    image_info.states.grid = ImageState::Failed;
                }
            }
        }

        let submission_i = wgpu.queue.submit(None).expect("Render queue should always accept submissions");
        wgpu.device.poll(wgpu::PollType::Wait { submission_index: Some(submission_i), timeout: None })?;

        Ok(Self {
            wgpu: wgpu.clone(),
            thread_pool,
            window,
            enable_decorations: cache.enable_decorations,
            enable_fullscreen: cache.enable_fullscreen,
            forgot_window_placement: cache.enable_fullscreen,
            center_window: cache.center_window,
            window_inner_extent: cache.window_inner_extent.unwrap_or_default(),
            window_windowed_inner_extent: cache.window_inner_extent,
            window_inner_extent_text: default!(),
            viewport_focused: default!(),
            reactive_mode: cache.reactive_mode,
            swapchain_kind: cache.swapchain_kind,
            image_dirs,
            images,
            cache_path,
            cache,
            selected_library_entries: default!(),
            missing_base_images,
            frame,
            central_rect: egui::Rect::ZERO,
            view_kind: ViewKind::Grid,
            grid_entries,
            grid_entry_i: default!(),
            grid_entries_selection: default!(),
            grid_entries_selection_kind: default!(),
            grid_background_context_menu_is_open: default!(),
            grid_cell_size,
            grid_cell_extent_text: default!(),
            grid_cell_space,
            grid_cell_strokes: default!(),
            grid_cell_context_menu_is_open: default!(),
            grid_cell_tags_menu_multi_selection: default!(),
            grid_scroll_offset: default!(),
            grid_view,
            grid_view_i: default!(),
            grid_view_pending_op: default!(),
            lookahead,
            lookahead_text: default!(),
            proximity,
            proximity_text: default!(),
            animation,
            residence,
            stream: default!(),
            sort_name_edit: default!(),
            new_tag_edit: default!(),
            tags,
            active_tag: default!(),
            tag_win_should_open: default!(),
            tag_win_button_menu_is_open: default!(),
            tag_win_button_pending_tag_op: default!(),
            tag_win_rename_edit: default!(),
            tag_win_time_stamp: default!(),
            tag_win_cursor_checked: default!(),
            details_grid_entry_i: default!(),
            details_dir_entries: Vec::with_capacity(DETAILS_ENTRY_COUNT),
            details_cell_size,
            details_cell_size_text: default!(),
            details_hovered_dir_entry_i: default!(),
            details_context_menu_is_open: default!(),
            details_levels: Vec::with_capacity(16),
            scroll_kind,
            ease_in_out_scroller,
            spring_damper_scroller,
            maintain_sample_rate: default!(),
            override_glsl_shaders: default!(),
            enable_override_glsl_shaders_checkbox,
            discord_app_ids,
            discord_enabled: default!(),
            discord_watching: default!(),
            discord_details_edit: default!(),
            discord_state_edit: default!(),
            discord_display_kind,
            scaler,
            iris_ship,
            from_iris,
            charon_ship,
            from_charon,
            to_hephaestus,
            to_demeter,
            from_demeter,
            to_thanatos,
            partial_tex_stash: default!(),
            to_demeter_stash: default!(),
            chunk_size,
            poll_ready: PollGroup::new(),
            manga,
            open_error_win: default!(),
            error_sx,
            error_rx,
            error_msg,
            frame_count: default!(),
            #[cfg(feature = "dev")]
            dev
        })
    }

    fn assess_partial_tex_ready(&mut self, partial_tex: PartialTex) {
        let PartialTex { tex, tex_id, captive, stage, index, cancel, .. } = partial_tex;
        let extent = tex.ref_into();

        if let Some((image, tex_ready)) = captive {
            if let Some(tex_ready) = tex_ready {
                tex_ready.signal();
            }
            self.to_thanatos.send(Soul::RgbaImage(image)).unwrap();
        }

        if cancel.check(None).is_err() {
            self.to_thanatos.send(Soul::TexId(tex_id)).unwrap();

            return
        }

        match stage {
            Stage::Grid => {
                let image_info = self.get_image_info_from_grid_entry_mut(index).unwrap();

                let old_image_state = mem::replace(&mut image_info.states.grid, ImageState::Ready { tex_id, extent });
                if let ImageState::Ready { tex_id, .. } = old_image_state {
                    self.to_thanatos.send(Soul::TexId(tex_id)).unwrap();
                }
            },
            Stage::Details => {
                let image_info = self.get_image_info_from_grid_entry_mut(index).unwrap();

                let old_image_state = mem::replace(&mut image_info.states.details, ImageState::Ready { tex_id, extent });
                if let ImageState::Ready { tex_id, .. } = old_image_state {
                    self.to_thanatos.send(Soul::TexId(tex_id)).unwrap();
                }
            },
            Stage::Manga => {
                let make_iris_info = || IrisInfo {
                    wgpu: self.wgpu.clone(),
                    tex,
                    tex_id,
                    index,
                    cancel,
                    dst_extent: self.manga.view[index].extent,
                    scaler: self.scaler.clone(),
                    ship: self.iris_ship.clone(),
                    to_thanatos: self.to_thanatos.clone()
                };

                match self.manga.filter {
                    FilterAccel::Gpu(GpuFilter::Nearest) if self.manga.scale_pc != 100 => {
                        let iris_info = make_iris_info();
                        self.thread_pool.enqueue_high(|| iris_sampler(iris_info, wgpu::FilterMode::Nearest));
                    },
                    FilterAccel::Gpu(GpuFilter::Bilinear) if self.manga.scale_pc != 100 => {
                        let iris_info = make_iris_info();
                        self.thread_pool.enqueue_high(|| iris_sampler(iris_info, wgpu::FilterMode::Linear));
                    },
                    FilterAccel::Gpu(GpuFilter::Blackman3) if self.manga.scale_pc != 100 => {
                        let iris_info = make_iris_info();
                        self.thread_pool.enqueue_high(|| iris_blackman(iris_info));
                    },
                    _ => self.manga.view[index].image_state = ImageStateManga::Ready { tex_id, extent }
                }
            }
        }
    }

    fn add_cell_extent_edits(&mut self, ui: &mut egui::Ui) {
        let (
            cell_text,
            cell_size,
            cell_space,
            rescale_kind
        ) = match self.view_kind {
            ViewKind::Grid => (
                &mut self.grid_cell_extent_text,
                &mut self.grid_cell_size,
                Some(&mut self.grid_cell_space),
                ViewKind::RescaleGrid
            ),
            ViewKind::Details => (
                &mut self.details_cell_size_text,
                &mut self.details_cell_size,
                None,
                ViewKind::RescaleDetails
            ),
            _ => return
        };
        cell_text.width.disabled = !cell_text.height.edit.is_empty();
        cell_text.height.disabled = !cell_text.width.edit.is_empty();

        let cell_edits_resps = cell_text.add_edits_with_dim_limits(ui, cell_size.into());
        cell_text.check_reify(ui, &cell_edits_resps);

        let try_set_cell_extent = |ui: &mut egui::Ui, cell_text: &mut Extent2dText, extent: Option<Extent2dF>| {
            if let Some(extent) = extent {
                cell_text.width.edit.clear();

                *cell_size = extent.into();
                if let Some(cell_space) = cell_space {
                    *cell_space = *cell_size + GRID_CELL_MARGIN.sum();
                }
                self.view_kind = rescale_kind;

                egui::Popup::close_all(ui);
            }
        };

        if cell_edits_resps.width().lost_focus() && enter_pressed(ui) {
            let extent = cell_text.width.edit.parse::<u32>().ok().map(|val| {
                let width = val.next_multiple_of(2) as f32;
                let height = width * ASPECT_RATIO_3_2;

                Extent2dF { width, height }
            });

            try_set_cell_extent(ui, cell_text, extent);
            cell_edits_resps.width().request_focus();
        } else if cell_edits_resps.height().lost_focus() && enter_pressed(ui) {
            let extent = cell_text.height.edit.parse::<u32>().ok().map(|val| {
                let width = (val as f32 / ASPECT_RATIO_3_2) as u32;
                let width = width.next_multiple_of(2) as f32;
                let height = width * ASPECT_RATIO_3_2;

                Extent2dF { width, height }
            });

            try_set_cell_extent(ui, cell_text, extent);
            cell_edits_resps.height().request_focus();
        }
    }

    fn add_viewport_extent_edits(&mut self, ui: &mut egui::Ui) {
        let window_inner_edit_resps = self.window_inner_extent_text.add_edits_with_dim_limits(ui, self.window_inner_extent);
        self.window_inner_extent_text.check_reify(ui, &window_inner_edit_resps);

        let mut try_set_window_inner_extent = |ui: &mut egui::Ui| {
            let window_inner_width = if self.window_inner_extent_text.width.edit.is_empty() {
                Some(self.window_inner_extent.width)
            } else {
                self.window_inner_extent_text.width.edit.parse::<u32>().ok().map(|val| val.max(800) as f32)
            };
            let window_inner_height = if self.window_inner_extent_text.height.edit.is_empty() {
                Some(self.window_inner_extent.height)
            } else {
                self.window_inner_extent_text.height.edit.parse::<u32>().ok().map(|val| val.max(600) as f32)
            };

            let window_inner_extent = window_inner_width.zip(window_inner_height);
            if let Some((width, height)) = window_inner_extent {
                ui.send_viewport_cmd(egui::ViewportCommand::InnerSize([width, height].into()));
                if self.center_window {
                    ui.send_viewport_cmd(egui::ViewportCommand::Center);
                }

                self.window_inner_extent_text.width.edit.clear();
                self.window_inner_extent_text.height.edit.clear();

                self.window_inner_extent = Extent2dF { width, height };
            }
        };
        if window_inner_edit_resps.width().lost_focus() && enter_pressed(ui) {
            try_set_window_inner_extent(ui);
            window_inner_edit_resps.width().request_focus();
        }
        if window_inner_edit_resps.height().lost_focus() && enter_pressed(ui) {
            try_set_window_inner_extent(ui);
            window_inner_edit_resps.height().request_focus();
        }
    }

    fn clear_grid_entries_selection(&mut self) {
        self.grid_cell_tags_menu_multi_selection.clear();

        self.grid_entries_selection.clear();
        self.grid_entries_selection_kind = None;
    }

    fn close_ui_and_clear_grid_entries_selection(&mut self, ui: &mut egui::Ui) {
        self.clear_grid_entries_selection();

        ui.close();
    }

    fn get_image_info_from_grid_entry_mut(&mut self, grid_entry_i: usize) -> Option<&mut ImageInfo> {
        get_image_info_from_grid_entry_mut(&mut self.images, &self.grid_entries, grid_entry_i)
    }

    fn get_pivot(&self) -> Pivot {
        let viewport_offset = self.manga.scroll_offset.y;
        let viewport_half_height = self.central_rect.height().div_euclid(2.);
        let pivot_offset = viewport_offset + viewport_half_height;

        let visible_page_i = self.manga.view[self.manga.visible_view.clone()]
            .partition_point(|page_info| page_info.offset < pivot_offset)
            .saturating_sub(1);
        let page_i = self.manga.visible_view.start + visible_page_i;
        let page_info = &self.manga.view[page_i];
        let page_inset_px = pivot_offset - page_info.offset;
        let page_inset_pc = page_inset_px / page_info.extent.height;

        Pivot {
            page_i,
            page_inset_pc
        }
    }

    fn init_grid_entries(&mut self) {
        init_grid_entries(&mut self.grid_entries, &mut self.cache, &mut self.images, &mut self.missing_base_images);
    }

    #[hotpath::measure]
    fn init_manga(&mut self, ui: &mut egui::Ui, selected_details_dir_entry_i: usize) -> Res1<()> {
        let dir_entry_info = &self.details_dir_entries[selected_details_dir_entry_i];
        let archive_path = Arc::new(dir_entry_info.path.clone());
        let archive = fs::File::open(archive_path.as_path())?;
        let archive = io::BufReader::new(archive);
        let mut archive = zip::ZipArchive::new(archive)?;

        self.manga.archive_pages.reserve_exact(archive.len());
        self.manga.view.reserve_exact(archive.len());

        for archive_i in 0..archive.len() {
            let page = archive.by_index(archive_i)?;
            let name = page.name().to_string();
            let mut page = io::BufReader::new(page);

            let ext = Path::new(name.as_str()).get_file_ext()?;
            let (image_kind, width, height) = match ext.to_ascii_lowercase().as_str() {
                "jpg" | "jpeg" => {
                    let mut decoder = jpeg_decoder::Decoder::new(page); // jpeg_decoder is used as it doesn't require Seek
                    decoder.read_info()?;
                    let decoder_info = decoder.info().unwrap();

                    (ImageKind::Jpeg, decoder_info.width as f32, decoder_info.height as f32)
                },
                "png" => {
                    let mut buf = [0; 24];
                    page.read_exact(&mut buf)?;

                    let width_slice = buf.get(16..20).unwrap();
                    let height_slice = buf.get(20..24).unwrap();
                    let width = u32::from_be_bytes(width_slice.try_into().unwrap());
                    let height = u32::from_be_bytes(height_slice.try_into().unwrap());

                    (ImageKind::Png, width as f32, height as f32)
                },
                "webp" => {
                    let mut buf = [0; zenwebp::ImageInfo::PROBE_BYTES];
                    page.read_exact(&mut buf)?;

                    let info = zenwebp::ImageInfo::from_bytes(&buf).map_err(|err| err.decompose().0)?;

                    (ImageKind::Webp, info.width as f32, info.height as f32)
                },
                _ => return Err(ErrVar::InvalidImageFormat { archive_i, name }.into())
            };

            self.manga.archive_pages.push(ArchivePageInfo { name, index: archive_i, image_kind, extent: [width, height].into() });
            self.manga.archive_pages_width = self.manga.archive_pages_width.max(width);
        }
        self.manga.archive_pages.sort_unstable_by(|a, b| a.name.cmp(&b.name));

        let mut view_page_offset = 0.;
        for archive_page_info in self.manga.archive_pages.iter() {
            let view_page_info = ViewPageInfo {
                archive_i: archive_page_info.index,
                image_kind: archive_page_info.image_kind,
                offset: view_page_offset,
                extent: archive_page_info.extent,
                image_state: default!(),
                gen_id: default!()
            };
            self.manga.view.push(view_page_info);

            view_page_offset += archive_page_info.extent.height;
        }
        self.manga.view_extent = [self.manga.archive_pages_width, view_page_offset].into();

        if let Some(preset) = self.grid_entries[self.details_grid_entry_i].preset {
            self.manga.apply_preset(&preset);
            self.manga.remember_settings = true;
        }

        self.manga.archive.set(archive);
        self.manga.archive_path.set(archive_path);
        self.manga.refresh_layout = Some(MangaLayoutInfo { viewport: self.central_rect });
        self.manga.poll_ready = Some(PollGroup::new());
        ui.clear_animations();
        self.animation.target = false;
        self.manga.to_thanatos.set(self.to_thanatos.clone());

        self.view_kind = ViewKind::Manga;

        Ok(())
    }

    fn refresh_grid_view(&mut self, ui: &mut egui::Ui) -> GridViewCellCounts {
        self.stream.flatten_drop(self.residence.clone(), &self.grid_view);
        let active_tag = self.active_tag.as_deref().unwrap();
        let set = self.tags.get(active_tag).unwrap();
        populate_grid_view(&mut self.grid_view, &self.grid_entries, set);

        let ResetResidence { row_cell_count, visible_cell_count } = self.reset_residence();
        self.stream.flatten_load(self.residence.clone(), 0..visible_cell_count, &self.grid_view);
        self.stream(ui);

        self.clear_grid_entries_selection();

        GridViewCellCounts { row: row_cell_count, max: self.grid_view.len() }
    }

    fn reset_grid_view(&mut self, ui: &mut egui::Ui) -> GridViewCellCounts {
        self.grid_view.clear();
        self.grid_view.extend(0..self.grid_entries.len());
        self.sort_grid_view();

        let ResetResidence { row_cell_count, visible_cell_count } = self.reset_residence();
        let stream_builder = StreamBuilder::default().with_load(self.residence.clone());
        self.stream.flatten_refresh(stream_builder, 0..visible_cell_count, &self.grid_view);
        self.stream(ui);

        self.clear_grid_entries_selection();
        self.grid_scroll_offset = 0.;
        self.animation.target = false;
        self.active_tag = None;

        GridViewCellCounts { row: row_cell_count, max: self.grid_view.len() }
    }

    fn reset_image_states_for_rescale(&mut self, ui: &mut egui::Ui) {
        for image_info in self.images.values_mut() {
            let new_image_states = match self.view_kind {
                ViewKind::RescaleGrid => ImageStates {
                    grid: ImageState::ShouldScale,
                    details: ImageState::ShouldScale
                },
                ViewKind::RescaleDetails => ImageStates {
                    grid: mem::take(&mut image_info.states.grid),
                    details: ImageState::ShouldScale
                },
                _ => return
            };
            let old_image_states = mem::replace(&mut image_info.states, new_image_states);

            for image_state in old_image_states {
                if let ImageState::Ready { tex_id, .. } = image_state {
                    self.to_thanatos.send(Soul::TexId(tex_id)).unwrap();
                }
            }
        }

        let ResetResidence { visible_cell_count, .. } = self.reset_residence();
        let stream_builder = StreamBuilder::default().with_load(self.residence.clone());
        self.stream.flatten_refresh(stream_builder, 0..visible_cell_count, &self.grid_view);
        self.stream(ui);

        self.grid_scroll_offset = 0.;
        self.animation.target = false;
    }

    fn reset_image_states_for_restart(&mut self) {
        for image_info in self.images.values_mut() {
            let new_image_states = ImageStates {
                grid: ImageState::ShouldScale,
                details: ImageState::ShouldScale
            };
            let old_image_states = mem::replace(&mut image_info.states, new_image_states);

            for image_state in old_image_states {
                if let ImageState::Ready { tex_id, .. } = image_state {
                    self.to_thanatos.send(Soul::TexId(tex_id)).unwrap();
                }
            }
        }
    }

    fn reset_residence(&mut self) -> ResetResidence {
        let max_cell_count = self.grid_view.len();

        let available_row_cell_count = (self.central_rect.width() - self.grid_cell_size.x).div(self.grid_cell_space.x).ceil() as usize;
            // ui.available_width() - (self.grid_cell_size.x * avail_row_cell_count - GRID_IMAGE_SPACING.x) <= self.grid_cell_size.x
        let available_col_cell_count = self.central_rect.height().div(self.grid_cell_space.y).ceil() as usize;
        let visible_cell_count = (available_row_cell_count * available_col_cell_count).min(max_cell_count);
        let row_cell_count = available_row_cell_count.min(max_cell_count);

        let resident_cell_count = (visible_cell_count + self.lookahead * available_row_cell_count).min(max_cell_count);
        self.residence = 0..resident_cell_count;

        ResetResidence {
            row_cell_count,
            visible_cell_count
        }
    }

    fn set_tint(&mut self) {
        let night_light_alpha = self.manga.night_light_alpha_pc / 100.;
        let mut night_light_tint = egui::Rgba::WHITE.blend(NIGHT_LIGHT.multiply(night_light_alpha));

        let white_level = (self.manga.white_level_pc / 100.).powf(2.2);
        night_light_tint[0] *= white_level;
        night_light_tint[1] *= white_level;
        night_light_tint[2] *= white_level;

        self.manga.night_light_tint = night_light_tint;
    }

    fn sort_grid_view(&mut self) {
        sort_grid_view(&mut self.grid_view, &self.grid_entries);
    }

    fn stop_scroll(&mut self, ui: &mut egui::Ui) {
        self.spring_damper_scroller.stop();

        ui.input_mut(|state| {
            state.wheel.unprocessed_wheel_delta = egui::Vec2::ZERO;
        });
    }

    fn stop_scroll_manga(&mut self, ui: &mut egui::Ui) {
        self.manga.spring_damper_scroller.stop();
        self.manga.stop_kinesis = true;

        ui.input_mut(|state| {
            state.wheel.unprocessed_wheel_delta = egui::Vec2::ZERO;
        });
    }

    fn stream(&mut self, ui: &mut egui::Ui) {
        for grid_entry_i in self.stream.drop.iter() {
            let grid_entry_info = &self.grid_entries[*grid_entry_i];

            if let Some(image_i) = grid_entry_info.image_i {
                let (_, image_info) = self.images.get_index_mut(image_i).unwrap();
                image_info.ref_count -= 1;

                if image_info.ref_count == 0 {
                    reap_tex(image_info, &self.to_thanatos);
                }
            }
        }

        let mut make_ferry_images_info = |load: &HashSet<usize>, tex_ready: bool| -> FerryImagesInfo {
            let ferry_image_infos = load.iter().copied()
                .filter_map(|grid_entry_i| {
                    let grid_entry_info = &mut self.grid_entries[grid_entry_i];

                    if let Some(image_i) = grid_entry_info.image_i {
                        let (image_file_name, image_info) = self.images.get_index_mut(image_i).unwrap();

                        return Some(FerryImageInfo {
                            image_file_name: image_file_name.clone(),
                            grid_entry_i,
                            op_syncs: image_info.get_ferry_op_syncs_with_incr(),
                            tex_ready: tex_ready.then(|| self.poll_ready.clone())
                        })
                    }

                    None
                })
                .collect::<Vec<_>>();

            FerryImagesInfo {
                ctx: ui,
                thread_pool: &self.thread_pool,
                image_dirs: self.image_dirs,
                base_image_kind: BaseImageKind::Cached,
                grid_cell_extent: self.grid_cell_size.into(),
                details_cell_extent: self.details_cell_size.into(),
                grid_ship: self.charon_ship.clone(),
                details_ship: self.charon_ship.clone(),
                ferry_image_infos,
                error_sx: self.error_sx.clone()
            }
        };

        ferry_images(make_ferry_images_info(&self.stream.load_first, true));
        ferry_images(make_ferry_images_info(&self.stream.load_after, false));
    }

    fn stream_manga(&mut self, ui: &mut egui::Ui, should_scale: bool) {
        if !self.manga.stream.drop.is_empty() {
            for view_i in self.manga.stream.drop.iter() {
                let page_info = &mut self.manga.view[*view_i];

                page_info.gen_id.incr();
                let old_image_state = mem::take(&mut page_info.image_state);

                if let ImageState::Ready { tex_id, .. } = old_image_state.into() {
                    self.to_thanatos.send(Soul::TexId(tex_id)).unwrap();
                }
            }
        }

        let make_ferry_images_info = |load: &HashSet<usize>, tex_ready: bool| -> FerryImagesInfoManga {
            let ferry_image_infos = load.iter().copied()
                .map(|view_i| {
                    let ViewPageInfo { archive_i, image_kind, extent, ref gen_id, .. } = self.manga.view[view_i];

                    let scale = if should_scale && let FilterAccel::Cpu(filter) = self.manga.filter {
                        Some(ScaleImageManga { extent, filter: filter.into() })
                    } else {
                        None
                    };

                    FerryImageInfoManga {
                        archive_i,
                        image_kind,
                        view_i,
                        scale,
                        cancel: gen_id.incr_with_check(),
                        tex_ready: tex_ready.and(self.manga.poll_ready.as_ref()).cloned()
                    }
                })
                .collect::<Vec<_>>();

            FerryImagesInfoManga {
                ctx: ui,
                thread_pool: &self.thread_pool,
                archive_path: self.manga.archive_path.clone(),
                ship: self.charon_ship.clone(),
                ferry_image_infos,
                error_sx: self.error_sx.clone()
            }
        };

        ferry_images_manga(make_ferry_images_info(&self.manga.stream.load_first, true));
        ferry_images_manga(make_ferry_images_info(&self.manga.stream.load_after, false));
    }

    #[hotpath::measure]
    fn stream_textures_stepped(&mut self) {
        while let Ok(scaled_tex) = self.from_iris.try_recv() {
            let ScaledTexManga { tex_id, index, cancel, extent } = scaled_tex;

            if cancel.check(None).is_err() {
                self.to_thanatos.send(Soul::TexId(tex_id)).unwrap();
            } else {
                self.manga.view[index].image_state = ImageStateManga::Ready { tex_id, extent };
            }
        }

        let mut sentinel = self.chunk_size;
        sentinel -= self.try_write_partial_tex(sentinel);

        while let Ok(partial_tex) = self.from_demeter.try_recv() {
            if partial_tex.offset == partial_tex.tex.height() as usize {
                self.assess_partial_tex_ready(partial_tex);
            } else {
                self.partial_tex_stash.push_back(partial_tex);
                sentinel -= self.try_write_partial_tex(sentinel);
            }
        }

        while let Some(image_info) = self.to_demeter_stash.front() {
            let image_size = image_info.image.as_raw().len();

            if image_size <= sentinel {
                let image_info = self.to_demeter_stash.pop_front().unwrap();
                self.to_demeter.send(image_info).unwrap();
                sentinel -= image_size;

                continue
            }

            break
        }

        while let Ok(res) = self.from_charon.try_recv() {
            match res {
                Ok(image_buf_info) => {
                    let image_size = image_buf_info.image.as_raw().len();
                    if image_size <= sentinel {
                        // Writable now
                        self.to_demeter.send(image_buf_info).unwrap();
                        sentinel -= image_size;

                        continue
                    }
                    if image_size > self.chunk_size {
                        // Clearable now
                        self.to_demeter.send(image_buf_info).unwrap();

                        continue
                    }

                    // Writable next time
                    self.to_demeter_stash.push_back(image_buf_info);

                    break
                },
                Err((stage, index)) => match stage {
                    Stage::Grid => self.get_image_info_from_grid_entry_mut(index).unwrap().states.grid = ImageState::Failed,
                    Stage::Details => self.get_image_info_from_grid_entry_mut(index).unwrap().states.details = ImageState::Failed,
                    Stage::Manga => self.manga.view[index].image_state = ImageStateManga::Failed
                }
            }
        }
    }

    fn try_write_partial_tex(&mut self, sentinel: usize) -> WrittenSize {
        if sentinel != 0 && let Some(partial_tex) = self.partial_tex_stash.front_mut() {
            let PartialTex { tex, captive, offset, .. } = partial_tex;
            let PartialTex { row_size, chunk_row_count, .. } = *partial_tex;

            let tex_height = tex.height() as usize;
            let remaining_row_count = tex_height.saturating_sub(*offset);
            let sentinel_row_count = sentinel / row_size;
            let write_row_count = chunk_row_count.min(sentinel_row_count).min(remaining_row_count);
            let last_write = write_row_count == remaining_row_count;
            let write_size = write_row_count * row_size;
            let write_tex = WriteTex { tex: tex.clone(), captive: captive.take(), offset: *offset, row_count: write_row_count, last_write };

            self.to_hephaestus.send(write_tex).unwrap();

            if last_write {
                let partial_tex = self.partial_tex_stash.pop_front().unwrap();
                self.assess_partial_tex_ready(partial_tex);
            } else {
                *offset += write_row_count;
            }

            return write_size
        }

        0
    }

    fn update_residence(&mut self, visible_row_range: &Range<usize>, row_cell_count: usize, max_cell_count: usize) -> ShouldStream {
        let proximity = self.proximity * row_cell_count;
        let lookahead = self.lookahead * row_cell_count;
        let visible_cell_range = (visible_row_range.start * row_cell_count)..(visible_row_range.end * row_cell_count);
        let mut new_residence = self.residence.clone();

        let range_starts_diff = visible_cell_range.start.saturating_sub(self.residence.start);
        let range_ends_diff = self.residence.end.saturating_sub(visible_cell_range.end);

        // Proximal end
        if range_ends_diff <= proximity {
            new_residence.end = visible_cell_range.end.add(lookahead).min(max_cell_count);
        }
        // Distal start
        if range_starts_diff >= lookahead + proximity {
            new_residence.start = visible_cell_range.start.saturating_sub(lookahead);
        }
        // Proximal start
        if range_starts_diff <= proximity {
            new_residence.start = visible_cell_range.start.saturating_sub(lookahead);
        }
        // Distal end
        if range_ends_diff >= lookahead + proximity {
            new_residence.end = visible_cell_range.end.add(lookahead).min(max_cell_count);
        }

        let cmp = self.residence.compare(&new_residence);
        let stream_builder = match cmp {
            RangeCmpResult::RangeEmpty |
            RangeCmpResult::CompletelyTheSame |
            RangeCmpResult::CompletelyIncluded { .. } |
            RangeCmpResult::MiddleIncluded { .. } =>
                return false,
            RangeCmpResult::NotIncludedBelow |
            RangeCmpResult::NotIncludedAbove =>
                StreamBuilder::default().with_drop(self.residence.clone()).with_load(new_residence.clone()),
            RangeCmpResult::EndIncluded { other_after, original_part_which_is_not_included, .. } =>
                StreamBuilder::default().with_drop(original_part_which_is_not_included).with_load(other_after),
            RangeCmpResult::StartIncluded { other_before, original_part_which_is_not_included, .. } =>
                StreamBuilder::default().with_drop(original_part_which_is_not_included).with_load(other_before),
            RangeCmpResult::SameStartOriginalShorter { other_after_not_included, .. } =>
                StreamBuilder::default().with_load(other_after_not_included),
            RangeCmpResult::SameStartOtherShorter { original_after_not_included, .. } =>
                StreamBuilder::default().with_drop(original_after_not_included),
            RangeCmpResult::SameEndOriginalShorter { other_before_not_included, .. } =>
                StreamBuilder::default().with_load(other_before_not_included),
            RangeCmpResult::SameEndOtherShorter { original_before_not_included, .. } =>
                StreamBuilder::default().with_drop(original_before_not_included)
        };
        self.stream.flatten_refresh(stream_builder, visible_cell_range, &self.grid_view);
        self.residence = new_residence;

        true
    }

    fn update_residence_manga(&mut self, visible_page_range: Range<usize>, max_page_count: usize) -> ShouldStream {
        let proximity = self.proximity;
        let lookahead = self.lookahead;
        let mut new_residence = self.manga.residence.clone();

        let range_starts_diff = visible_page_range.start.saturating_sub(self.manga.residence.start);
        let range_ends_diff = self.manga.residence.end.saturating_sub(visible_page_range.end);

        // Proximal end
        if range_ends_diff <= proximity {
            new_residence.end = visible_page_range.end.add(lookahead).min(max_page_count);
        }
        // Distal start
        if range_starts_diff >= lookahead + proximity {
            new_residence.start = visible_page_range.start.saturating_sub(lookahead);
        }
        // Proximal start
        if range_starts_diff <= proximity {
            new_residence.start = visible_page_range.start.saturating_sub(lookahead);
        }
        // Distal end
        if range_ends_diff >= lookahead + proximity {
            new_residence.end = visible_page_range.end.add(lookahead).min(max_page_count);
        }

        let cmp = self.manga.residence.compare(&new_residence);
        let stream_builder = match cmp {
            RangeCmpResult::RangeEmpty |
            RangeCmpResult::CompletelyTheSame |
            RangeCmpResult::CompletelyIncluded { .. } |
            RangeCmpResult::MiddleIncluded { .. } =>
                return false,
            RangeCmpResult::NotIncludedBelow |
            RangeCmpResult::NotIncludedAbove =>
                StreamBuilder::default().with_drop(self.manga.residence.clone()).with_load(new_residence.clone()),
            RangeCmpResult::EndIncluded { other_after, original_part_which_is_not_included, .. } =>
                StreamBuilder::default().with_drop(original_part_which_is_not_included).with_load(other_after),
            RangeCmpResult::StartIncluded { other_before, original_part_which_is_not_included, .. } =>
                StreamBuilder::default().with_drop(original_part_which_is_not_included).with_load(other_before),
            RangeCmpResult::SameStartOriginalShorter { other_after_not_included, .. } =>
                StreamBuilder::default().with_load(other_after_not_included),
            RangeCmpResult::SameStartOtherShorter { original_after_not_included, .. } =>
                StreamBuilder::default().with_drop(original_after_not_included),
            RangeCmpResult::SameEndOriginalShorter { other_before_not_included, .. } =>
                StreamBuilder::default().with_load(other_before_not_included),
            RangeCmpResult::SameEndOtherShorter { original_before_not_included, .. } =>
                StreamBuilder::default().with_drop(original_before_not_included)
        };
        self.manga.stream.refresh_manga(stream_builder, visible_page_range);
        self.manga.residence = new_residence;

        true
    }

    #[cfg(feature = "dev")]
    fn dev_win(&mut self, ui: &mut egui::Ui) {
        if user_requested(ui, Request::OpenDevWin) {
            self.dev.open_win = !self.dev.open_win;
        }

        let dev::Dev {
            open_win,
            constrain_context_menu_pos,
            capture_context_menu_pos,
            context_menu_infos,
            manga_scroll_offset,
            ..
        } = &mut self.dev;

        let min_label_width = Cell::new(0_f32);

        let mut show_context_menus_grid = |ui: &mut egui::Ui, constrain_context_menu_pos: &mut bool| {
            for (label, dev::Extent2dDev { pos, text }) in Arr(Stage::INTRO_LABELS).zip2(context_menu_infos.fields_mut()) {
                ui.scope(|ui| {
                    ui.set_min_width(min_label_width.get());
                    ui.label(label);
                    min_label_width.set(min_label_width.get().max(ui.min_size().x));
                });

                let edit_resps = text.add_edits_with_dim_limits(ui, *pos);
                text.check_reify(ui, &edit_resps);

                for (resp, dim_val, dim_edit) in edit_resps.zip3(pos.fields_mut(), text.fields_mut().map(|buf| &mut buf.edit)) {
                    if resp.has_focus() {
                        let delta = ui.input(|state| {
                            if state.key_pressed(egui::Key::ArrowUp) {
                                return Some(1.)
                            }

                            if state.key_pressed(egui::Key::ArrowDown) {
                                return Some(-1.)
                            }

                            None
                        });

                        if let Some(delta) = delta {
                            *dim_val += delta;
                            *constrain_context_menu_pos = true;
                        }
                    }

                    if resp.lost_focus() && enter_pressed(ui) {
                        if let Ok(parsed) = dim_edit.parse::<u32>() {
                            *dim_val = parsed as f32;
                            *constrain_context_menu_pos = true;

                            dim_edit.clear();
                        }

                        resp.request_focus();
                    }
                }

                ui.end_row();
            }
        };

        let show_win = |ui: &mut egui::Ui| {
            add_pseudo_heading(ui, "Context menus");

            ui.horizontal(|ui| {
                ui.checkbox(constrain_context_menu_pos, "Constrain");
                *capture_context_menu_pos = ui.button("Capture").clicked();
            });

            egui::Grid::new("context_menus_grid")
                .num_columns(2)
                .show(ui, |ui| show_context_menus_grid(ui, capture_context_menu_pos));

            add_pseudo_heading(ui, "Manga");

            egui::Grid::new("manga_grid")
                .num_columns(2)
                .show(ui, |ui| {
                    ui.scope(|ui| {
                        ui.set_min_width(min_label_width.get());
                        ui.label("Offset:");
                        min_label_width.set(min_label_width.get().max(ui.min_size().x));
                    });

                    let limits = Extent2dTextLimits {
                        char_count: None,
                        width: DIM_EDIT_WIDTH + 50.
                    };
                    manga_scroll_offset.text.add_edits(ui, limits, manga_scroll_offset.pos);

                    ui.end_row();
                });
        };

        let win = egui::Window::new("Dev")
            .open(open_win)
            .min_width(SUBMENU_WIDTH_LRG + 100.)
            .show(ui, show_win);

        self.dev.win_contains_pointer = win.is_some_and(|win| win.response.contains_pointer());
    }

    fn error_win(&mut self, ui: &mut egui::Ui) {
        egui::Window::new("Error")
            .open(&mut self.open_error_win)
            .auto_sized()
            .show(ui, |ui| ui.label(self.error_msg.as_str()));
    }

    #[hotpath::measure]
    fn central_panel_grid(&mut self, ui: &mut egui::Ui) {
        self.stream_textures_stepped();

        self.tag_win(ui); // Can mut grid view - must be called first

        // Grid view
        let background_resp = ui.scope_builder(
            egui::UiBuilder::new().sense(egui::Sense::click()),
            |ui| self.grid_view(ui)
        )
        .response;

        // Grid entries selection
        if background_resp.clicked() || background_resp.secondary_clicked() {
            self.clear_grid_entries_selection();
        }

        self.grid_background_context_menu(background_resp);
    }

    fn grid_background_context_menu(&mut self, background_resp: egui::Response) {
        let close_behaviour = match background_resp.clicked_elsewhere() {
            true => egui::PopupCloseBehavior::CloseOnClickOutside,
            false => egui::PopupCloseBehavior::IgnoreClicks
        };

        let menu = egui::Popup::context_menu(&background_resp)
            .style(menu_style)
            .close_behavior(close_behaviour)
            .show(|ui| self.common_grid_submenus(ui));

        if menu.is_some() && !self.grid_background_context_menu_is_open {
            self.visit_common_context_menu_text_edits(ClearingVisitor);
        }

        self.grid_background_context_menu_is_open = menu.is_some();
    }

    fn central_panel_details(&mut self, ui: &mut egui::Ui) {
        self.stream_textures_stepped();

        self.details_view(ui);
    }

    #[hotpath::measure]
    fn central_panel_manga(&mut self, ui: &mut egui::Ui) {
        self.stream_textures_stepped();

        // Scale layout
        let allow_rubber_banding_y = if let Some(MangaLayoutInfo { viewport }) = self.manga.refresh_layout.take() {
            let scale = self.manga.scale_pc as f32 / 100.;
            let pivot = self.get_pivot();

            for page_info in self.manga.view.drain(..) {
                if let ImageStateManga::Ready { tex_id, .. } = page_info.image_state {
                    self.to_thanatos.send(Soul::TexId(tex_id)).unwrap();
                }
            }

            let limit = self.wgpu.device.limits().max_texture_dimension_2d as f32;
            let mut page_scaled_offset = 0.;
            for page in self.manga.archive_pages.iter() {
                let max_width_scale = limit / page.extent.width;
                let max_height_scale = limit / page.extent.height;
                let scale = scale.min(max_width_scale).min(max_height_scale);
                let width_scaled = page.extent.width.mul(scale).round();
                let height_scaled = page.extent.height.mul(scale).round();
                let extent = [width_scaled, height_scaled].into();

                self.manga.view.push(ViewPageInfo {
                    image_kind: page.image_kind,
                    archive_i: page.index,
                    offset: page_scaled_offset,
                    extent,
                    image_state: default!(),
                    gen_id: default!()
                });

                page_scaled_offset += height_scaled;
            }
            let view_width = self.manga.archive_pages_width.mul(scale).round()
                .div(2.).ceil().mul(2.); // Round to a multiple of 2 to avoid subpixel alignment
            self.manga.view_extent = [view_width, page_scaled_offset].into();

            let viewport_offset = viewport.top();
            let viewport_half_height = viewport.height().div_euclid(2.);
            let pivot_page_info = &self.manga.view[pivot.page_i];
            let new_viewport_offset = pivot_page_info.offset +
                pivot.page_inset_pc.mul(pivot_page_info.extent.height) -
                viewport_half_height;
            let viewport_translation = new_viewport_offset - viewport_offset;
            let new_viewport = viewport.translate([0., viewport_translation].into());
            self.manga.scroll_offset.y = new_viewport_offset;

            let start_visible = self.manga.view.partition_point(|page_info| page_info.offset < new_viewport_offset)
                .saturating_sub(1);
            let end_visible = self.manga.view.partition_point(|page_info| page_info.offset <= new_viewport.bottom())
                .min(self.manga.view.len());
            self.manga.residence = start_visible.saturating_sub(self.lookahead)..end_visible.add(self.lookahead).min(self.manga.view.len());
            self.manga.visible_view = start_visible..end_visible;

            self.manga.stream.clear();
            for view_i in self.manga.residence.clone() {
                if self.manga.visible_view.contains(&view_i) {
                    self.manga.stream.load_first.insert(view_i);
                } else {
                    self.manga.stream.load_after.insert(view_i);
                }
            }
            self.stream_manga(ui, self.manga.scale_pc != 100 && matches!(self.manga.filter, FilterAccel::Cpu(_)));

            // Disable rubber banding for a frame - when (up)scaling, the new viewport offset will likely overshoot the current scroll area max offset, flinging the viewport back where it came from.
            // The scroll area will update its max scroll offset once the min size of the content Ui is updated.
            false
        } else {
            true
        };

        let (
            dt,
            WheelState {
                wheel_delta_raw,
                wheel_delta_smoothed
            },
            PointerStateManga {
                hover_pos,
                pointer_moved,
                primary_down,
                secondary_down,
                primary_pressed,
                secondary_pressed,
                middle_pressed,
                secondary_released,
                extra2_released
            }
        ) = (
            get_dt(ui, &self.window),
            get_wheel_state(ui),
            get_pointer_state_manga(ui)
        );

        // Hide cursor
        let check_hide_cursor = !(primary_down || secondary_down) && !ui.any_popup_open();
        if check_hide_cursor &&
            let Some(HideCursor { anchor_time: Some(anchor_time), state }) = self.manga.enable_hide_cursor.as_mut() &&
            let Some(hover_pos) = hover_pos
        {
            match state {
                HideCursorState::Waiting => {
                    if pointer_moved {
                        *anchor_time = now!();
                    } else {
                        let elapsed = anchor_time.elapsed().as_secs_f32();
                        let remaining = self.manga.hide_cursor_after.sub(elapsed).at_least(0.);

                        // Timeout - hide cursor
                        if remaining == 0. {
                            ui.send_viewport_cmd(egui::ViewportCommand::CursorVisible(false));

                            *state = HideCursorState::Hiding { anchor_pos: hover_pos };
                        } else {
                            ui.request_repaint_after_secs(remaining);
                        }
                    }
                },
                HideCursorState::Hiding { anchor_pos } => {
                    if pointer_moved {
                        let anchor_delta = hover_pos.sub(*anchor_pos).length();

                        if anchor_delta > self.manga.hide_cursor_dead_zone {
                            ui.send_viewport_cmd(egui::ViewportCommand::CursorVisible(true));

                            *anchor_time = now!();
                            *state = HideCursorState::Waiting;
                        }
                    } else {
                        // Snap cursor back to anchor
                        ui.send_viewport_cmd(egui::ViewportCommand::CursorPosition(*anchor_pos));
                    }
                }
            }
        }

        // Bookmark
        if let Some(scroll_offset_y) = self.manga.go_to_scroll_offset_y.take() {
            self.manga.scroll_offset.y = scroll_offset_y;
        }

        // Toggle scroll mode
        if middle_pressed {
            self.manga.scroll_mode.toggle();

            match self.manga.scroll_mode {
                ScrollMode::Auto => {
                    self.manga.spring_damper_scroller.stop();
                    self.manga.auto_scroll_vel = default!();
                },
                ScrollMode::Normal => {
                    self.manga.auto_scroller.stop();
                }
            }
        }

        let scroll_offset_x_centered = self.manga.view_extent.width.sub(self.central_rect.width()).div_euclid(2.).at_least(0.);
        let scroll_area_info = match self.manga.scroll_mode {
            ScrollMode::Auto => {
                self.manga.auto_scroller.step(ui, dt, wheel_delta_raw);
                self.manga.auto_scroll_vel += self.manga.auto_scroller.delta;

                if secondary_pressed && self.manga.auto_scroll_vel.is_sign_positive() ||
                    primary_pressed && self.manga.auto_scroll_vel.is_sign_negative()
                {
                    self.manga.auto_scroll_vel *= -1.;
                }

                let max_scroll_offset = self.manga.view_extent.height - self.central_rect.height();
                let scroll_offset_y = (self.manga.scroll_offset.y + dt * self.manga.auto_scroll_vel).clamp(0., max_scroll_offset);

                if [0., max_scroll_offset].contains(&self.manga.scroll_offset.y) {
                    self.manga.auto_scroll_vel = default!();
                }

                ui.request_repaint();

                ScrollAreaInfo {
                    scroll_source: ScrollSource::NONE,
                    drag_by: egui::PointerButton::Primary,
                    allow_kinesis: false,
                    scroll_offset: [scroll_offset_x_centered, scroll_offset_y].into(),
                    scroll_multiplier: default!()
                }
            },
            ScrollMode::Normal if secondary_down => {
                let stop_scroll = secondary_pressed || primary_pressed;
                if stop_scroll { self.stop_scroll_manga(ui); }

                if let Some(hover_pos) = hover_pos {
                    match secondary_pressed {
                        // Begin drag
                        true => self.manga.secondary_drag_anchor_pos = hover_pos,
                        // Dragging
                        false => if hover_pos != self.manga.secondary_drag_anchor_pos { //$ askdjhalksjdhlaksjhd
                            ui.send_viewport_cmd(egui::ViewportCommand::CursorVisible(false));
                        }
                    }
                }

                let (
                    scroll_source,
                    scroll_multiplier
                ) = match self.manga.scroll_kind {
                    ScrollKind::EaseInOut => {
                        (
                            ScrollSource::DRAG | ScrollSource::MOUSE_WHEEL,
                            self.manga.ease_in_out_scroller.multiplier
                        )
                    }
                    ScrollKind::SpringDamper => {
                        let wheel_delta = if self.manga.spring_damper_scroller.should_smooth && !stop_scroll { wheel_delta_smoothed } else { wheel_delta_raw };
                        let equilibrium_offset = wheel_delta * self.manga.spring_damper_scroller.multiplier;

                        self.manga.spring_damper_scroller.step(ui, dt, equilibrium_offset);

                        (
                            ScrollSource::DRAG,
                            self.manga.spring_damper_scroller.multiplier
                        )
                    }
                };
                self.manga.scroll_offset_y_anchor.get_or_insert(self.manga.scroll_offset.y.round());

                ScrollAreaInfo {
                    scroll_source,
                    drag_by: egui::PointerButton::Secondary,
                    allow_kinesis: !self.manga.stop_kinesis.take(),
                    scroll_offset: self.manga.scroll_offset + [0., self.manga.spring_damper_scroller.delta].into(),
                    scroll_multiplier: [1.0, scroll_multiplier].into()
                }
            },
            ScrollMode::Normal => {
                let stop_scroll = secondary_released || primary_pressed;
                if stop_scroll { self.stop_scroll_manga(ui); }

                if secondary_released && self.manga.enable_hide_cursor.is_none() {
                    ui.send_viewport_cmd(egui::ViewportCommand::CursorVisible(true));
                }

                let (
                    scroll_source,
                    scroll_multiplier
                ) = match self.manga.scroll_kind {
                    ScrollKind::EaseInOut => {
                        (
                            ScrollSource::ALL,
                            self.manga.ease_in_out_scroller.multiplier
                        )
                    },
                    ScrollKind::SpringDamper => {
                        let mut equilibrium_offset = 0.;

                        // Snap to top of first visible page
                        if extra2_released {
                            self.manga.spring_damper_scroller.stop();
                            equilibrium_offset += self.manga.scroll_offset.y - self.manga.view[self.manga.visible_view.start].offset;
                        }

                        let wheel_delta = if self.manga.spring_damper_scroller.should_smooth && !stop_scroll { wheel_delta_smoothed } else { wheel_delta_raw };
                        equilibrium_offset += wheel_delta * self.manga.spring_damper_scroller.multiplier;

                        self.manga.spring_damper_scroller.step(ui, dt, equilibrium_offset);

                        (
                            ScrollSource::DRAG | ScrollSource::SCROLL_BAR,
                            self.manga.spring_damper_scroller.multiplier
                        )
                    }
                };
                let scroll_offset_y = self.manga.scroll_offset_y_anchor.take().unwrap_or(self.manga.scroll_offset.y);

                ScrollAreaInfo {
                    scroll_source,
                    drag_by: egui::PointerButton::Primary,
                    allow_kinesis: !self.manga.stop_kinesis.take(),
                    scroll_offset: [scroll_offset_x_centered, scroll_offset_y + self.manga.spring_damper_scroller.delta].into(),
                    scroll_multiplier: [1.0, scroll_multiplier].into()
                }
            }
        };

        let ScrollAreaInfo { scroll_source, drag_by, allow_kinesis, scroll_offset, scroll_multiplier } = scroll_area_info;
        let new_scroll_offset = egui::ScrollArea::both()
            .auto_shrink(false)
            .scroll_source(scroll_source)
            .drag_by(drag_by)
            .kinesis(allow_kinesis)
            .rubber_banding([false, allow_rubber_banding_y].into())
            .scroll_offset(scroll_offset)
            .horizontal_scroll_bar_visibility(ScrollBarVisibility::AlwaysHidden)
            .wheel_scroll_multiplier(scroll_multiplier)
            .show_viewport(ui, |ui, viewport| self.show_viewport_manga(ui, viewport))
            .state.unclamped_offset();

        #[cfg(feature = "dev")] {
            self.dev.manga_scroll_offset.pos = new_scroll_offset.into();
        }

        match new_scroll_offset == self.manga.scroll_offset {
            true =>
                self.manga.scroll_offset = new_scroll_offset.round(),
            false => {
                self.manga.scroll_offset = new_scroll_offset;

                egui::Popup::close_all(ui);
            }
        }
    }

    fn show_viewport_manga(&mut self, ui: &mut egui::Ui, viewport: egui::Rect) {
        ui.set_min_size([
            self.manga.view_extent.width.at_least(self.central_rect.width()),
            self.manga.view_extent.height].into()
        );
        ui.set_clip_rect(self.central_rect);
        ui.spacing_mut().item_spacing = egui::Vec2::splat(0.0);

        // Note: partition_point gives the index of the point at which the predicate ceases to be true (ie. the index of the next partition)
        let start_visible = self.manga.view.partition_point(|page_info| page_info.offset < viewport.min.y)
            .saturating_sub(1); // ..so sat sub to go back to the index where page_info.offset < viewport.min.y
        let end_visible = self.manga.view.partition_point(|page_info| page_info.offset <= viewport.max.y)
            .min(self.manga.view.len());
        self.manga.visible_view = start_visible..end_visible;

        if self.update_residence_manga(self.manga.visible_view.clone(), self.manga.view.len()) {
            self.stream_manga(ui, self.manga.scale_pc != 100 && matches!(self.manga.filter, FilterAccel::Cpu(_)));
        }

        if self.manga.poll_ready.as_ref().is_some_and(PollGroup::is_ready) {
            self.animation.target = true;
            self.manga.poll_ready = None;
        }
        let opacity = self.animation.get_opacity(ui);
        ui.set_opacity(opacity);

        ui.add_space(self.manga.view[start_visible].offset);

        // Wait until all pages are ready to show something
        let mut visible_pages_are_decisive = true;
        for view_i in self.manga.visible_view.clone() {
            if let ImageStateManga::None = self.manga.view[view_i].image_state {
                visible_pages_are_decisive = false;

                break
            }
        }

        let mut resp_unions = None::<egui::Response>;
        for view_i in self.manga.visible_view.clone() {
            let page_extent = self.manga.view[view_i].extent;
            let (page_rect, page_resp) = ui.allocate_exact_size([ui.min_size().x, page_extent.height].into(), egui::Sense::click());

            let image_resp = visible_pages_are_decisive.and_then(||
                try_add_image_manga(ui, &mut self.manga.view[view_i].image_state, page_rect, self.manga.night_light_tint)
            );
            shadow!(page_resp if let Some(image_resp) = image_resp => page_resp | image_resp);

            match resp_unions.as_mut() {
                Some(unions) => *unions |= page_resp,
                None => resp_unions = Some(page_resp)
            }
        }

        if let Some(resp_union) = resp_unions {
            self.context_menu_manga(viewport, resp_union);
        }

        // let info = &[
        //     format!("visible : {:?}", start_visible..end_visible),
        //     format!("resi    : {:?}", self.manga.residence),
        //     format!("viewport: {}", viewport),
        // ];

        // egui::Window::new("").show(ui, |ui| {
        //     ui.set_width(550.);
        //     ui.style_mut().override_font_id = Some(egui::FontId::monospace(18.0));

        //     for i in info {
        //         ui.label(i);
        //     }
        // });
    }

    fn context_menu_manga(&mut self, viewport: egui::Rect, resp: egui::Response) {
        let close_behaviour = match resp.clicked_elsewhere() &&
            cfg_select! { feature = "dev" => !self.dev.win_contains_pointer, _ => true }
        {
            true => egui::PopupCloseBehavior::CloseOnClickOutside,
            false => egui::PopupCloseBehavior::IgnoreClicks
        };

        let menu = egui::Popup::context_menu(&resp)
            .style(menu_style)
            .close_behavior(close_behaviour);

        #[cfg(feature = "dev")]
        shadow!(menu if self.dev.constrain_context_menu_pos => menu.at_position(self.dev.context_menu_infos.manga.pos.into()));

        let menu = menu.show(|ui| {
            if let Some(hide_cursor) = self.manga.enable_hide_cursor.as_mut() {
                ui.send_viewport_cmd(egui::ViewportCommand::CursorVisible(true));

                hide_cursor.state = HideCursorState::Waiting;
            }

            ui.menu_button("Save", |ui| self.save_submenu_manga(ui));

            ui.separator();

            ui.menu_button("Cursor", |ui| self.cursor_submenu_manga(ui));
            ui.menu_button("Levels", |ui| self.levels_submenu_manga(ui));
            ui.menu_button("Scale", |ui| self.scale_submenu_manga(ui, viewport));

            ui.separator();

            self.display_submenu_common(ui);
            self.misc_submenu_common(ui);
            self.scroll_submenu_common(ui, Stage::Manga);

            ui.separator();

            exit_button(ui);
        });

        match menu.as_ref() {
            #[cfg_attr(not(feature = "dev"), allow(unused_variables))]
            Some(menu) => {
                if !self.manga.context_menu_is_open {
                    self.visit_common_context_menu_text_edits(ClearingVisitor);
                    self.manga.visit_context_menu_text_edits(ClearingVisitor);
                }

                #[cfg(feature = "dev")]
                if self.dev.capture_context_menu_pos.take() {
                    self.dev.context_menu_infos.manga.pos = menu.response.rect.min.into();
                }
            }
            None => {
                // Hide cursor on close
                if self.manga.context_menu_is_open && let Some(hide_cursor) = self.manga.enable_hide_cursor.as_mut() {
                    hide_cursor.anchor_time = Some(now!());
                    hide_cursor.state = HideCursorState::Waiting;
                }
            }
        }

        self.manga.context_menu_is_open = menu.is_some();
    }

    fn save_submenu_manga(&mut self, ui: &mut egui::Ui) {
        ui.set_min_width(SUBMENU_WIDTH_LRG);

        add_pseudo_heading(ui, "Bookmark");

        if ui.button("Set").clicked() {
            let pivot = self.get_pivot();

            let grid_entry_info = &mut self.grid_entries[self.details_grid_entry_i];
            grid_entry_info.bookmark = Some(pivot);
        }

        let bookmark = &mut self.grid_entries[self.details_grid_entry_i].bookmark;

        ui.add_enabled_ui(bookmark.is_some(), |ui| {
            if ui.button("Clear").clicked() {
                *bookmark = None;
            }

            if ui.button("Jump").clicked() {
                let pivot = bookmark.unwrap();
                let viewport_half_height = self.central_rect.height().div_euclid(2.);

                let page_info = &self.manga.view[pivot.page_i];
                let scroll_offset_y = page_info.offset +
                    pivot.page_inset_pc.mul(page_info.extent.height) -
                    viewport_half_height;

                self.manga.go_to_scroll_offset_y = Some(scroll_offset_y);
            }
        });

        add_pseudo_heading(ui, "Settings");

        let mut checked = self.manga.remember_settings;
        let remember_current_settings_checkbox_resp = ui.checkbox(&mut checked, "Remember");
        if remember_current_settings_checkbox_resp.clicked() {
            self.manga.remember_settings = checked;
        }
    }

    fn cursor_submenu_manga(&mut self, ui: &mut egui::Ui) {
        let mut checked = self.manga.enable_hide_cursor.is_some();
        let hide_cursor_checkbox_resp = ui.checkbox(&mut checked, "Hide");
        if hide_cursor_checkbox_resp.clicked() {
            match checked {
                true => self.manga.enable_hide_cursor = Some(default!()),
                false => {
                    self.manga.enable_hide_cursor = None;
                }
            }
        }

        ui.spacing_mut().slider_width = SUBMENU_WIDTH_SML;

        ui.add_enabled_ui(self.manga.enable_hide_cursor.is_some(), |ui| {
            ui.label("After:");

            ui.add(egui::Slider::new(&mut self.manga.hide_cursor_after, 0.0..=10.)
                .clamping(egui::SliderClamping::Always));

            ui.label("Dead zone:");

            ui.add(egui::Slider::new(&mut self.manga.hide_cursor_dead_zone, 0.0..=200.)
                .clamping(egui::SliderClamping::Always)
                .fixed_decimals(0));
        });
    }

    fn levels_submenu_manga(&mut self, ui: &mut egui::Ui) {
        ui.spacing_mut().slider_width = SUBMENU_WIDTH_SML;

        ui.label("Night light:");

        let night_light_alpha_slider_resp = ui.add(egui::Slider::new(&mut self.manga.night_light_alpha_pc, 0.0..=100.)
            .clamping(egui::SliderClamping::Always)
            .fixed_decimals(0));

        if night_light_alpha_slider_resp.dragged() || night_light_alpha_slider_resp.lost_focus() && enter_pressed(ui) {
            self.set_tint();
        }

        ui.label("Page:");

        let white_level_slider_resp = ui.add(egui::Slider::new(&mut self.manga.white_level_pc, 0.0..=100.)
            .clamping(egui::SliderClamping::Always)
            .fixed_decimals(0));

        if white_level_slider_resp.dragged() || white_level_slider_resp.lost_focus() && enter_pressed(ui) {
            self.set_tint();
        }

        ui.label("Background:");

        let background_level_slider_resp = ui.add(egui::Slider::new(&mut self.manga.background_level_pc, 0.0..=100.)
            .clamping(egui::SliderClamping::Always)
            .fixed_decimals(0));

        if background_level_slider_resp.dragged() || background_level_slider_resp.lost_focus() && enter_pressed(ui) {
            let mut background: egui::Rgba = DARK_GRAY.into();

            let background_level = self.manga.background_level_pc / 100.;
            background[0] *= background_level;
            background[1] *= background_level;
            background[2] *= background_level;

            self.frame = self.frame.fill(background.into());
        }
    }

    fn scale_submenu_manga(&mut self, ui: &mut egui::Ui, viewport: egui::Rect) {
        const SCALE_PC_MIN: u32 = 25;
        const SCALE_PC_MAX: u32 = 300;

        ui.spacing_mut().slider_width = SUBMENU_WIDTH_SML;

        let scale_slider_resp = ui.add(egui::Slider::new(&mut self.manga.scale_pc, SCALE_PC_MIN..=SCALE_PC_MAX)
            .clamping(egui::SliderClamping::Always)
            .fixed_decimals(0)
            .step_by(5.));

        if scale_slider_resp.drag_stopped() || scale_slider_resp.lost_focus() && enter_pressed(ui) {
            self.manga.refresh_layout = Some(MangaLayoutInfo { viewport });
        }

        ui.separator();

        ui.with_layout(egui::Layout::top_down_justified(egui::Align::Center), |ui| {
            if ui.button("25").clicked() {
                self.manga.flag_restream(ui, SCALE_PC_MIN, viewport);
            }
            if ui.button("50").clicked() {
                self.manga.flag_restream(ui, 50, viewport);
            }
            if ui.button("75").clicked() {
                self.manga.flag_restream(ui, 75, viewport);
            }
            if ui.button("100").clicked() {
                self.manga.flag_restream(ui, 100, viewport);
            }

            ui.separator();

            if ui.button("125").clicked() {
                self.manga.flag_restream(ui, 125, viewport);
            }
            if ui.button("150").clicked() {
                self.manga.flag_restream(ui, 150, viewport);
            }
            if ui.button("175").clicked() {
                self.manga.flag_restream(ui, 175, viewport);
            }
            if ui.button("200").clicked() {
                self.manga.flag_restream(ui, 200, viewport);
            }

            ui.separator();

            if ui.button("225").clicked() {
                self.manga.flag_restream(ui, 225, viewport);
            }
            if ui.button("250").clicked() {
                self.manga.flag_restream(ui, 250, viewport);
            }
            if ui.button("275").clicked() {
                self.manga.flag_restream(ui, 275, viewport);
            }
            if ui.button("300").clicked() {
                self.manga.flag_restream(ui, SCALE_PC_MAX, viewport);
            }
        });
    }

    fn kernel_submenu_manga(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("grid")
            .num_columns(2)
            .show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_min_width(SUBMENU_WIDTH_SML);

                    add_pseudo_heading(ui, "CPU");

                    if ui.radio(matches!(self.manga.filter, FilterAccel::Cpu(CpuFilter::Box)), "Box").clicked() {
                        self.manga.filter = FilterAccel::Cpu(CpuFilter::Box);
                    }
                    if ui.radio(matches!(self.manga.filter, FilterAccel::Cpu(CpuFilter::Bilinear)), "Bilinear").clicked() {
                        self.manga.filter = FilterAccel::Cpu(CpuFilter::Bilinear);
                    }
                    if ui.radio(matches!(self.manga.filter, FilterAccel::Cpu(CpuFilter::Blackman3)), "Blackman 3").clicked() {
                        self.manga.filter = FilterAccel::Cpu(CpuFilter::Blackman3);
                    }
                    if ui.radio(matches!(self.manga.filter, FilterAccel::Cpu(CpuFilter::CatmullRom)), "Catmull-Rom").clicked() {
                        self.manga.filter = FilterAccel::Cpu(CpuFilter::CatmullRom);
                    }
                    if ui.radio(matches!(self.manga.filter, FilterAccel::Cpu(CpuFilter::Gaussian)), "Gaussian").clicked() {
                        self.manga.filter = FilterAccel::Cpu(CpuFilter::Gaussian);
                    }
                    if ui.radio(matches!(self.manga.filter, FilterAccel::Cpu(CpuFilter::Hamming)), "Hamming").clicked() {
                        self.manga.filter = FilterAccel::Cpu(CpuFilter::Hamming);
                    }
                    if ui.radio(matches!(self.manga.filter, FilterAccel::Cpu(CpuFilter::Lanczos3)), "Lanczos 3").clicked() {
                        self.manga.filter = FilterAccel::Cpu(CpuFilter::Lanczos3);
                    }
                    if ui.radio(matches!(self.manga.filter, FilterAccel::Cpu(CpuFilter::Mitchell)), "Mitchell").clicked() {
                        self.manga.filter = FilterAccel::Cpu(CpuFilter::Mitchell);
                    }
                });

                ui.vertical(|ui| {
                    ui.set_min_width(SUBMENU_WIDTH_SML);

                    add_pseudo_heading(ui, "GPU");

                    if ui.radio(matches!(self.manga.filter, FilterAccel::Gpu(GpuFilter::Nearest)), "Nearest").clicked() {
                        self.manga.filter = FilterAccel::Gpu(GpuFilter::Nearest);
                    }

                    if ui.radio(matches!(self.manga.filter, FilterAccel::Gpu(GpuFilter::Bilinear)), "Bilinear").clicked() {
                        self.manga.filter = FilterAccel::Gpu(GpuFilter::Bilinear);
                    }

                    if ui.radio(matches!(self.manga.filter, FilterAccel::Gpu(GpuFilter::Blackman3)), "Blackman 3").clicked() {
                        self.manga.filter = FilterAccel::Gpu(GpuFilter::Blackman3);
                    }
                });

                ui.end_row();
            });
    }

    fn common_grid_submenus(&mut self, ui: &mut egui::Ui) {
        self.display_submenu_common(ui);
        self.library_submenu_common(ui);
        self.misc_submenu_common(ui);
        self.scroll_submenu_common(ui, Stage::Grid);

        ui.separator();

        exit_button(ui);
    }

    fn display_submenu_common(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("Display", |ui| {
            ui.set_min_width(SUBMENU_WIDTH_LRG);

            if !self.enable_fullscreen {
                let mut checked = self.center_window;
                let center_window_checkbox_resp = ui.checkbox(&mut checked, "Center");
                if center_window_checkbox_resp.clicked() {
                    if checked {
                        ui.send_viewport_cmd(egui::ViewportCommand::Center);
                    }

                    self.center_window = checked;
                }

                let mut checked = self.enable_decorations;
                let enable_decorations_checkbox_resp = ui.checkbox(&mut checked, "Decorations");
                if enable_decorations_checkbox_resp.is_pointer_button_down_on() {
                    ui.request_repaint(); // Keep rendering leading into decorations toggle - works around window outer/inner rect artifacts
                }
                if enable_decorations_checkbox_resp.clicked() {
                    ui.send_viewport_cmd(egui::ViewportCommand::DecorationsEx { enable: checked, center_window: self.center_window });

                    self.enable_decorations = checked;
                }
            }

            let mut checked = self.enable_fullscreen;
            let enable_fullscreen_checkbox_resp = ui.checkbox(&mut checked, "Fullscreen");
            if enable_fullscreen_checkbox_resp.clicked() {
                self.close_ui_and_clear_grid_entries_selection(ui);

                match checked {
                    true => {
                        self.window_windowed_inner_extent = Some(self.window_inner_extent);
                        if !self.enable_decorations {
                            ui.send_viewport_cmd(egui::ViewportCommand::Decorations(true)); // Else there's a line artifact at the top of the screen
                        }
                        ui.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
                    },
                    false => {
                        ui.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                        if !self.enable_decorations {
                            ui.send_viewport_cmd(egui::ViewportCommand::Decorations(false));
                        }
                        if self.forgot_window_placement.take() && let Some(extent) = self.window_windowed_inner_extent {
                            ui.send_viewport_cmd(egui::ViewportCommand::InnerSize(extent.into()));
                        }
                        if self.center_window {
                            ui.send_viewport_cmd(egui::ViewportCommand::Center);
                        }
                    }
                }

                self.enable_fullscreen = checked;
            }

            ui.menu_button("Reactive mode", |ui| {
                ui.set_min_width(SUBMENU_WIDTH_SML);

                if ui.radio(self.reactive_mode == ReactiveMode::On, ReactiveMode::On.as_str()).clicked() {
                    self.reactive_mode = ReactiveMode::On;
                }
                if ui.radio(self.reactive_mode == ReactiveMode::Off, ReactiveMode::Off.as_str()).clicked() {
                    self.reactive_mode = ReactiveMode::Off;
                }
                if ui.radio(self.reactive_mode == ReactiveMode::Windowed, ReactiveMode::Windowed.as_str()).clicked() {
                    self.reactive_mode = ReactiveMode::Windowed;
                }
            });

            ui.menu_button("Swapchain", |ui| {
                ui.set_min_width(SUBMENU_WIDTH_SML);

                // Tooltips read global style - set and reset around menu
                let global_style = ui.global_style();
                let show_tooltips_only_when_still = global_style.interaction.show_tooltips_only_when_still;
                let tooltip_delay = global_style.interaction.tooltip_delay;
                ui.global_style_mut(|global| {
                    global.interaction.show_tooltips_only_when_still = false;
                    global.interaction.tooltip_delay = 0.;
                });

                let native_selected = self.swapchain_kind == SwapchainKind::Native;
                let resp = ui.radio(native_selected, SwapchainKind::Native.as_str());
                if resp.clicked() {
                    self.swapchain_kind = SwapchainKind::Native;
                }
                if !native_selected && self.cache.swapchain_kind != SwapchainKind::Native {
                    resp.on_hover_text(REQUIRES_RESTART);
                }

                let dxgi_selected = self.swapchain_kind == SwapchainKind::Dxgi;
                let resp = ui.radio(dxgi_selected, SwapchainKind::Dxgi.in_case(Case::Upper));
                if resp.clicked() {
                    self.swapchain_kind = SwapchainKind::Dxgi;
                }
                if !dxgi_selected && self.cache.swapchain_kind != SwapchainKind::Dxgi {
                    resp.on_hover_text(REQUIRES_RESTART);
                }

                ui.global_style_mut(|global| {
                    global.interaction.show_tooltips_only_when_still = show_tooltips_only_when_still;
                    global.interaction.tooltip_delay = tooltip_delay;
                });
            });

            if !self.enable_fullscreen {
                add_pseudo_heading(ui, "Extents");

                egui::Grid::new("grid")
                    .num_columns(2)
                    .show(ui, |ui| {
                        if !matches!(self.view_kind, ViewKind::Manga) {
                            ui.label("Image:");

                            ui.horizontal(|ui| self.add_cell_extent_edits(ui));

                            ui.end_row();
                        }

                        ui.label("Viewport:");

                        ui.horizontal(|ui| self.add_viewport_extent_edits(ui));

                        ui.end_row();
                    });
            }
        });
    }

    fn library_submenu_common(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("Library", |ui| {
            ui.set_min_width(SUBMENU_WIDTH_LRG);

            let new_button_resp = ui.button("New");
            let remove_button_resp = ui.add_enabled(!self.selected_library_entries.is_empty(), egui::Button::new("Remove"));

            if !self.cache.library.is_empty() {
                ui.separator();

                for (i, dir) in self.cache.library.iter().enumerate() {
                    let mut checked = self.selected_library_entries.contains(&i);
                    let dir_checkbox_resp = ui.checkbox(&mut checked, dir.to_string_lossy());

                    if dir_checkbox_resp.clicked() {
                        match checked {
                            true => self.selected_library_entries.insert(i),
                            false => self.selected_library_entries.remove(&i)
                        };
                    }
                }
            }

            if new_button_resp.clicked() {
                let dirs = rfd::FileDialog::new().pick_folders();

                if let Some(dirs) = dirs {
                    for dir in dirs {
                        self.cache.library.insert(dir);
                    }

                    self.view_kind = ViewKind::Restart;
                }
            }

            if remove_button_resp.clicked() {
                let mut i = 0;
                self.cache.library.retain(|_| {
                    let retain = !self.selected_library_entries.contains(&i);
                    i += 1;

                    retain
                });
                self.selected_library_entries.clear();

                self.view_kind = ViewKind::Restart;
            }
        });
    }

    fn misc_submenu_common(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("Misc.", |ui| {
            ui.set_max_width(SUBMENU_WIDTH_LRG);

            let lookahead_lynchpin = make_galley(ui, "Lookahead:".into(), egui::TextStyle::Body);
            let min_col_width = lookahead_lynchpin.rect.width();

            add_pseudo_heading(ui, "Animation");

            egui::Grid::new("grid_animation")
                .num_columns(2)
                .min_col_width(min_col_width)
                .show(ui, |ui| {
                    ui.label("Duration:");

                    self.animation.dur_text.display.clear();
                    write!(self.animation.dur_text.display, "{:.2}", self.animation.dur).unwrap();

                    let animation_dur_edit_resp = egui::TextEdit::singleline(&mut self.animation.dur_text.edit)
                        .hint_text(&self.animation.dur_text.display)
                        .show(ui)
                        .response
                        .response;

                    self.animation.dur_text.check_reify(ui, animation_dur_edit_resp.ref_into());

                    if animation_dur_edit_resp.lost_focus() && enter_pressed(ui) {
                        if let Ok(dur) = self.animation.dur_text.edit.parse::<f32>() {
                            self.animation.dur_text.edit.clear();
                            self.animation.dur = dur.max(0.1);
                        }

                        animation_dur_edit_resp.request_focus();
                    }

                    ui.end_row();
                });

            ui.menu_button("Easing", |ui| {
                ui.set_min_width(SUBMENU_WIDTH_SML);

                add_enum_radios(ui, &mut self.animation.kind);
            });

            add_pseudo_heading(ui, "Prefetch");

            egui::Grid::new("grid_prefetch")
                .num_columns(2)
                .min_col_width(min_col_width)
                .show(ui, |ui| {
                    ui.label(lookahead_lynchpin);

                    self.lookahead_text.display.clear();
                    write!(self.lookahead_text.display, "{}", self.lookahead).unwrap();

                    let lookahead_edit_resp = egui::TextEdit::singleline(&mut self.lookahead_text.edit)
                        .hint_text(&self.lookahead_text.display)
                        .show(ui)
                        .response
                        .response;

                    self.lookahead_text.check_reify(ui, lookahead_edit_resp.ref_into());

                    if lookahead_edit_resp.lost_focus() && enter_pressed(ui) {
                        if let Ok(lookahead) = self.lookahead_text.edit.parse::<usize>() {
                            self.lookahead_text.edit.clear();
                            self.lookahead = lookahead.max(2);
                        }

                        lookahead_edit_resp.request_focus();
                    }

                    ui.end_row();

                    ui.label("Proximity:");

                    self.proximity_text.display.clear();
                    write!(self.proximity_text.display, "{}", self.proximity).unwrap();

                    let proximity_edit_resp = egui::TextEdit::singleline(&mut self.proximity_text.edit)
                        .hint_text(&self.proximity_text.display)
                        .show(ui)
                        .response
                        .response;

                    self.proximity_text.check_reify(ui, proximity_edit_resp.ref_into());

                    if proximity_edit_resp.lost_focus() && enter_pressed(ui) {
                        if let Ok(proximity) = self.proximity_text.edit.parse::<usize>() {
                            self.proximity_text.edit.clear();
                            self.proximity = proximity.clamp(1, self.lookahead - 1);
                        }

                        proximity_edit_resp.request_focus();
                    }

                    ui.end_row();
                });

            add_pseudo_heading(ui, "Resampling");

            ui.menu_button("Kernel", |ui| self.kernel_submenu_manga(ui));
        });
    }

    fn scroll_submenu_common(&mut self, ui: &mut egui::Ui, stage: Stage) {
        ui.menu_button("Scroll", |ui| {
            ui.set_max_width(SUBMENU_WIDTH_LRG);

            if let Stage::Manga = stage {
                add_pseudo_heading(ui, "Wheel");
            }

            let (
                scroll_kind,
                ease_in_out_scroller,
                spring_damper_scroller
            ) = match stage {
                Stage::Grid | Stage::Details => (
                    &mut self.scroll_kind,
                    &mut self.ease_in_out_scroller,
                    &mut self.spring_damper_scroller
                ),
                Stage::Manga => (
                    &mut self.manga.scroll_kind,
                    &mut self.manga.ease_in_out_scroller,
                    &mut self.manga.spring_damper_scroller
                )
            };

            if ui.radio(*scroll_kind == ScrollKind::SpringDamper, "Spring-Damper").clicked() {
                *scroll_kind = ScrollKind::SpringDamper;
            }
            if ui.radio(*scroll_kind == ScrollKind::EaseInOut, "Ease In-Out").clicked() {
                *scroll_kind = ScrollKind::EaseInOut;
            }

            let multiplier_lynchpin = make_galley(ui, "Multiplier:".into(), egui::TextStyle::Body);
            let min_col_width = multiplier_lynchpin.rect.width();

            match scroll_kind {
                ScrollKind::EaseInOut => {
                    egui::Grid::new("grid_wheel_ease_in_out")
                        .num_columns(2)
                        .min_col_width(min_col_width)
                        .show(ui, |ui| {
                            ui.label(multiplier_lynchpin.clone());

                            ease_in_out_scroller.multiplier_text.display.clear();
                            write!(ease_in_out_scroller.multiplier_text.display, "{:.2}", ease_in_out_scroller.multiplier).unwrap();
                            let multiplier_edit_resp = egui::TextEdit::singleline(&mut ease_in_out_scroller.multiplier_text.edit)
                                .hint_text(&ease_in_out_scroller.multiplier_text.display)
                                .show(ui)
                                .response
                                .response;

                            ease_in_out_scroller.multiplier_text.check_reify(ui, multiplier_edit_resp.ref_into());

                            if multiplier_edit_resp.lost_focus() && enter_pressed(ui) {
                                if let Ok(multiplier) = ease_in_out_scroller.multiplier_text.edit.parse::<f32>() {
                                    ease_in_out_scroller.multiplier_text.edit.clear();
                                    ease_in_out_scroller.multiplier = multiplier.max(0.1);
                                }

                                multiplier_edit_resp.request_focus();
                            }

                            ui.end_row();
                        });
                },
                ScrollKind::SpringDamper => {
                    ui.checkbox(&mut spring_damper_scroller.should_smooth, "Smooth");

                    egui::Grid::new("grid_wheel_spring_damper")
                        .num_columns(2)
                        .min_col_width(min_col_width)
                        .show(ui, |ui| {
                            spring_damper_scroller.update_display();

                            ui.label(multiplier_lynchpin.clone());

                            let multiplier_edit_resp = egui::TextEdit::singleline(&mut spring_damper_scroller.multiplier_text.edit)
                                .hint_text(&spring_damper_scroller.multiplier_text.display)
                                .show(ui)
                                .response
                                .response;

                            spring_damper_scroller.multiplier_text.check_reify(ui, multiplier_edit_resp.ref_into());

                            if multiplier_edit_resp.lost_focus() && enter_pressed(ui) {
                                if let Ok(multiplier) = spring_damper_scroller.multiplier_text.edit.parse::<f32>() {
                                    spring_damper_scroller.multiplier_text.edit.clear();
                                    spring_damper_scroller.multiplier = multiplier.max(0.1);
                                }

                                multiplier_edit_resp.request_focus();
                            }

                            ui.end_row();

                            ui.label("Stiffness:");

                            let stiffness_edit_resp = egui::TextEdit::singleline(&mut spring_damper_scroller.stiffness_text.edit)
                                .hint_text(&spring_damper_scroller.stiffness_text.display)
                                .show(ui)
                                .response
                                .response;

                            spring_damper_scroller.stiffness_text.check_reify(ui, stiffness_edit_resp.ref_into());

                            if stiffness_edit_resp.lost_focus() && enter_pressed(ui) {
                                if let Ok(stiffness) = spring_damper_scroller.stiffness_text.edit.parse::<u32>() {
                                    spring_damper_scroller.stiffness_text.edit.clear();
                                    spring_damper_scroller.update_stiffness(stiffness.max(1) as f32);
                                }

                                stiffness_edit_resp.request_focus();
                            }

                            ui.end_row();

                            ui.label("Bounce:");

                            let bounce_edit_resp = egui::TextEdit::singleline(&mut spring_damper_scroller.bounce_text.edit)
                                .hint_text(&spring_damper_scroller.bounce_text.display)
                                .show(ui)
                                .response
                                .response;

                            spring_damper_scroller.bounce_text.check_reify(ui, bounce_edit_resp.ref_into());

                            if bounce_edit_resp.lost_focus() && enter_pressed(ui) {
                                if let Ok(bounce) = spring_damper_scroller.bounce_text.edit.parse::<f32>() {
                                    spring_damper_scroller.bounce_text.edit.clear();
                                    spring_damper_scroller.update_bounce(bounce.max(0.1));
                                }

                                bounce_edit_resp.request_focus();
                            }

                            ui.end_row();
                        });
                }
            }

            if let Stage::Manga = stage {
                add_pseudo_heading(ui, "Auto");

                egui::Grid::new("grid_auto")
                    .num_columns(2)
                    .min_col_width(min_col_width)
                    .show(ui, |ui| {
                        ui.label(multiplier_lynchpin);

                        self.manga.auto_scroller.multiplier_text.display.clear();
                        write!(self.manga.auto_scroller.multiplier_text.display, "{:.2}", self.manga.auto_scroller.multiplier).unwrap();
                        let multiplier_edit_resp = egui::TextEdit::singleline(&mut self.manga.auto_scroller.multiplier_text.edit)
                            .hint_text(&self.manga.auto_scroller.multiplier_text.display)
                            .show(ui)
                            .response
                            .response;

                        self.manga.auto_scroller.multiplier_text.check_reify(ui, multiplier_edit_resp.ref_into());

                        if multiplier_edit_resp.lost_focus() && enter_pressed(ui) {
                            if let Ok(multiplier) = self.manga.auto_scroller.multiplier_text.edit.parse::<f32>() {
                                self.manga.auto_scroller.multiplier_text.edit.clear();
                                self.manga.auto_scroller.multiplier = multiplier.max(0.1);
                            }

                            multiplier_edit_resp.request_focus();
                        }

                        ui.end_row();
                    });
            }
        });
    }

    fn tag_win(&mut self, ui: &mut egui::Ui) {
        if let Some(PendingTagOp { tag, op }) = self.tag_win_button_pending_tag_op.take() {
            let tag_is_active = self.active_tag.as_ref().is_some_and(|active_tag| active_tag == &tag);

            match op {
                TagOp::Rename => {
                    let set = self.tags.remove(&tag).unwrap();
                    let tag: Rc<str> = Rc::from(self.tag_win_rename_edit.as_str());

                    if tag_is_active {
                        self.active_tag = Some(tag.clone());
                    }
                    self.tags.insert(tag, set);

                    self.tag_win_rename_edit.clear();
                },
                TagOp::Remove => {
                    self.tags.remove(&tag);

                    if tag_is_active {
                        self.reset_grid_view(ui);
                    }
                }
            }
        }

        let max_rect = ui.max_rect();
        let tag_win_rect = egui::Rect::from_min_size(
            max_rect.min,
            [250.0, (max_rect.height() - FRAME_INNER_MARGIN).max(0.0)].into()
        );

        let tag_win_resp = self.tag_win_should_open.and_then(|| {
            egui::Window::new("tag_win")
                .fixed_rect(tag_win_rect)
                .title_bar(false)
                .fade_in(true)
                .fade_out(true)
                .show(ui.ctx(), |ui| {
                    ui.with_layout(egui::Layout::top_down_justified(egui::Align::Center), |ui| {
                        ui.heading("Tags");

                        ui.separator();

                        self.tag_win_buttons(ui);

                        ui.take_available_space();
                    });
                })
        })
        .map(|shown| shown.response);

        if !self.tag_win_button_menu_is_open {
            let (
                hover_pos,
                window_is_fullscreen_or_maximised
            ) = ui.input(|state| {
                let viewport = state.viewport();

                (
                    state.pointer.hover_pos(),
                    viewport.fullscreen.unwrap() || viewport.maximized.unwrap()
                )
            });

            match hover_pos {
                Some(hover_pos) => { // Cursor inside window
                    self.tag_win_cursor_checked = false;

                    match tag_win_resp.as_ref() {
                        Some(tag_win_resp) => { // Tag win open
                            match tag_win_resp.contains_pointer() {
                                true => self.tag_win_time_stamp = Some(now!()),
                                false => if hover_pos.x > tag_win_resp.rect.right() {
                                    self.tag_win_time_stamp = None;
                                    self.tag_win_should_open = false;
                                }
                            }

                            if tag_win_resp.clicked() {
                                self.clear_grid_entries_selection();
                            }
                        }
                        None => if window_is_fullscreen_or_maximised { // Tag win closed
                            let cursor_catch_rect = egui::Rect::everything_left_of(self.central_rect.left());

                            if cursor_catch_rect.contains(hover_pos) {
                                self.tag_win_time_stamp = Some(now!());
                                self.tag_win_should_open = true;
                            }
                        }
                    }
                }
                None => if !self.tag_win_cursor_checked { // Cursor outside window
                    let mut cursor_pos = POINT::default();
                    if unsafe { GetCursorPos(&mut cursor_pos).is_err() } {
                        return
                    }
                    #[allow(clippy::cast_precision_loss)]
                    let cursor_pos = egui::pos2(cursor_pos.x as f32, cursor_pos.y as f32);

                    let window_inner_rect = ui.ctx().input(|state| state.viewport().inner_rect).unwrap();
                    let cursor_catch_rect = egui::Rect::everything_left_of(window_inner_rect.left()); // Cursor exited the window

                    if cursor_catch_rect.contains(cursor_pos) {
                        self.tag_win_time_stamp = Some(now!());
                        self.tag_win_should_open = true;
                    }

                    self.tag_win_cursor_checked = true;
                }
            }

            if let Some(tag_win_time_stamp) = self.tag_win_time_stamp && tag_win_time_stamp.elapsed() > Duration::from_secs(3) {
                self.tag_win_time_stamp = None;
                self.tag_win_should_open = false;
            }
        }
    }

    fn tag_win_buttons(&mut self, ui: &mut egui::Ui) {
        let all_button_resp = ui.button("All");

        if all_button_resp.clicked() && self.active_tag.is_some() {
            self.reset_grid_view(ui);
        }
        if self.active_tag.is_none() {
            all_button_resp.highlight();
        }

        let mut tag_button_clicked = None;
        for (tag, set) in self.tags.iter() {
            if set.is_empty() { continue }

            let tag_button_resp = ui.button(tag.as_ref());

            egui::Popup::context_menu(&tag_button_resp)
                .style(menu_style)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    self.tag_win_button_menu_is_open = true;

                    let tag_rename_edit_resp = egui::TextEdit::singleline(&mut self.tag_win_rename_edit)
                        .hint_text("Rename")
                        .show(ui)
                        .response;

                    tag_rename_edit_resp.request_focus();

                    if tag_rename_edit_resp.lost_focus() && enter_pressed(ui) {
                        if self.tag_win_rename_edit.is_empty() {
                            tag_rename_edit_resp.request_focus();
                        } else {
                            self.tag_win_button_pending_tag_op = Some(PendingTagOp { tag: tag.clone(), op: TagOp::Rename });

                            ui.close();
                        }
                    }

                    let tag_remove_button_resp = ui.button("Remove");
                    if tag_remove_button_resp.clicked() {
                        self.tag_win_button_pending_tag_op = Some(PendingTagOp { tag: tag.clone(), op: TagOp::Remove });

                        ui.close();
                    }
                })
                .inspect(|tag_button_menu| if tag_button_menu.response.should_close() {
                    self.tag_win_time_stamp = Some(now!());
                    self.tag_win_button_menu_is_open = false;
                });

            let tag_is_active = matches!(self.active_tag.as_ref(), Some(active_tag) if tag == active_tag);
            shadow!(tag_button_resp if tag_is_active => tag_button_resp.highlight());

            // Switch tag view
            if tag_button_resp.clicked() && !tag_is_active {
                tag_button_clicked = Some((tag, set));
            }
        }

        if let Some((tag, set)) = tag_button_clicked {
            self.active_tag = Some(tag.clone());

            self.stream.flatten_drop(self.residence.clone(), &self.grid_view);
            populate_grid_view(&mut self.grid_view, &self.grid_entries, set);

            let ResetResidence { visible_cell_count, .. } = self.reset_residence();
            self.stream.flatten_load(self.residence.clone(), 0..visible_cell_count, &self.grid_view);
            self.stream(ui);

            self.clear_grid_entries_selection();
            self.grid_scroll_offset = 0.;
            self.animation.target = false;
        }
    }

    fn grid_view(&mut self, ui: &mut egui::Ui) {
        if user_requested(ui, Request::ClearSelection) && !egui::Popup::is_any_open(ui) {
            self.clear_grid_entries_selection();
        }

        if self.grid_view.is_empty() {
            let (_, background_rect) = ui.allocate_space(ui.available_size());

            let msg = "Library is currently empty - right-click to add directories.";
            let font_id = ui.style().text_styles.get(&egui::TextStyle::Body).unwrap().clone();
            let text_color = ui.visuals().text_color();
            let galley = ui.painter().layout_no_wrap(msg.to_string(), font_id, text_color);

            let galley_pos = egui::Align2::CENTER_CENTER.align_size_within_rect(galley.size(), background_rect).min;
            ui.painter().galley(galley_pos, galley, text_color);

            return
        }

        let GridViewCellCounts { row: row_cell_count, max: max_cell_count } = match self.grid_view_pending_op.take() {
            Some(GridViewOp::Reset) => self.reset_grid_view(ui),
            Some(GridViewOp::Refresh) => self.refresh_grid_view(ui),
            _ => {
                let row_cell_count = (ui.available_width() - self.grid_cell_space.x).div(self.grid_cell_space.x).ceil() as usize;
                let max_cell_count = self.grid_view.len();

                GridViewCellCounts { row: row_cell_count.clamp(1, max_cell_count), max: max_cell_count }
            }
        };
        let max_row_count = max_cell_count.div_ceil(row_cell_count);
        let scroll_content_height = max_row_count as f32 * self.grid_cell_space.y - GRID_CELL_MARGIN.sum().y;
        let max_scroll_offset = scroll_content_height.sub(self.central_rect.height()).at_least(0.);

        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            // Force scroll area to acknowledge cell spacing, else layout breaks
            ui.spacing_mut().item_spacing = GRID_CELL_MARGIN.sum();

            let (
                scroll_source,
                scroll_offset
            ) = match self.scroll_kind {
                ScrollKind::EaseInOut => {
                    (
                        ScrollSource::SCROLL_BAR | ScrollSource::MOUSE_WHEEL,
                        self.grid_scroll_offset
                    )
                },
                ScrollKind::SpringDamper => {
                    let (
                        WheelState {
                            wheel_delta_raw,
                            wheel_delta_smoothed
                        },
                        PointerState {
                            primary_pressed,
                            secondary_pressed
                        }
                    ) = (
                        get_wheel_state(ui),
                        get_pointer_state(ui)
                    );
                    let stop_scroll = primary_pressed || secondary_pressed;

                    if stop_scroll {
                        self.stop_scroll(ui);
                    } else {
                        let dt = get_dt(ui, &self.window);

                        let wheel_delta = if self.manga.spring_damper_scroller.should_smooth && !stop_scroll { wheel_delta_smoothed } else { wheel_delta_raw };
                        let equilibrium_offset = wheel_delta * self.spring_damper_scroller.multiplier;
                        self.spring_damper_scroller.step(ui, dt, equilibrium_offset);
                    }

                    (
                        ScrollSource::SCROLL_BAR,
                        (self.grid_scroll_offset + self.spring_damper_scroller.delta).clamp(0., max_scroll_offset)
                    )
                }
            };

            let new_grid_scroll_offset = egui::ScrollArea::new([false, true])
                .auto_shrink(false)
                .scroll_source(scroll_source)
                .wheel_scroll_multiplier([1.0, self.ease_in_out_scroller.multiplier].into())
                .vertical_scroll_offset(scroll_offset)
                .show_rows(ui, self.grid_cell_size.y, max_row_count, |ui, row_range| {
                    if self.update_residence(&row_range, row_cell_count, max_cell_count) {
                        self.stream(ui);
                    }

                    let available_rect = ui.available_rect_before_wrap();

                    let table_width = row_cell_count as f32 * self.grid_cell_space.x - GRID_CELL_MARGIN.sum().x;
                    let table_rect = egui::Rect::from_center_size(
                        available_rect.center(),
                        [table_width, available_rect.height()].into()
                    );

                    ui.scope_builder(egui::UiBuilder::new().max_rect(table_rect), |ui| {
                        let table_row_count = row_range.end - row_range.start;
                        self.grid_table(ui, row_range.start, max_cell_count, table_row_count, row_cell_count);
                    });
                })
                .state.unclamped_offset().y;

            let clip_stroke_rect = (
                new_grid_scroll_offset > 0. &&
                new_grid_scroll_offset < max_scroll_offset
            )
            .then_some(self.central_rect);
            for rect in self.grid_cell_strokes.drain(..) {
                stroke_rect(ui, rect, clip_stroke_rect);
            }

            #[allow(clippy::float_cmp)]
            match new_grid_scroll_offset == self.grid_scroll_offset {
                true =>
                    self.grid_scroll_offset = new_grid_scroll_offset.round(),
                false => {
                    self.grid_scroll_offset = new_grid_scroll_offset;

                    if self.grid_cell_context_menu_is_open.is_some() && let Some(SelectionKind::Single) = self.grid_entries_selection_kind {
                        self.clear_grid_entries_selection();

                        self.grid_cell_context_menu_is_open = None;
                    }

                    egui::Popup::close_all(ui);
                }
            }
        });
    }

    fn grid_table(&mut self, ui: &mut egui::Ui, row_start: usize, max_cell_count: usize, row_count: usize, row_cell_count: usize) {
        egui_extras::TableBuilder::new(ui)
            .striped(false)
            .vscroll(false)
            .cell_layout(egui::Layout::top_down(egui::Align::Center))
            .cell_margin(GRID_CELL_MARGIN)
            .edge_margin([false, false])
            .columns(egui_extras::Column::initial(self.grid_cell_size.x).at_most(self.grid_cell_size.x), row_cell_count)
            .body(|body| {
                body.rows(self.grid_cell_size.y, row_count, |mut row| {
                    self.grid_view_i = (row_start + row.index()) * row_cell_count;

                    while row.col_index() < row_cell_count && self.grid_view_i < max_cell_count {
                        row.col(|ui| self.grid_cell(ui));

                        self.grid_view_i += 1;
                    }
                });
            });
    }

    fn grid_cell(&mut self, ui: &mut egui::Ui) {
        self.grid_entry_i = self.grid_view[self.grid_view_i];
        let grid_entry_info = &self.grid_entries[self.grid_entry_i];
        let image_info = get_image_info_mut(&mut self.images, grid_entry_info.image_i);

        let cell_resp = match image_info {
            Some(ImageInfo { states, .. }) =>
                try_add_image(ui, &mut states.grid, &grid_entry_info.stem, &self.poll_ready, Some(&mut self.animation)),
            None => alloc_paint_text_centered_margin(ui, &grid_entry_info.stem)
        };

        // Select cell or switch view
        let ctrl_held = ui.input(|state| state.modifiers.ctrl);
        if cell_resp.clicked() {
            match ctrl_held {
                true => {
                    match self.grid_entries_selection.contains(&self.grid_entry_i) {
                        true => self.grid_entries_selection.remove(&self.grid_entry_i),
                        false => self.grid_entries_selection.insert(self.grid_entry_i)
                    };

                    self.grid_entries_selection_kind = match self.grid_entries_selection.len() {
                        0 => None,
                        1 => Some(SelectionKind::Single),
                        _ => Some(SelectionKind::Multi)
                    }
                },
                false => {
                    self.details_grid_entry_i = self.grid_entry_i;
                    self.details_dir_entries.clear();

                    match grid_entry_info.file_kind {
                        FileKind::Dir |
                        FileKind::Junction => replace_dir_entries(&mut self.details_dir_entries, &grid_entry_info.path),
                        _ => self.details_dir_entries.push(
                            DirEntryInfo {
                                path: grid_entry_info.path.clone(),
                                stem: grid_entry_info.stem.to_string(),
                                file_kind: grid_entry_info.file_kind
                            }
                        )
                    }

                    self.clear_grid_entries_selection();
                    self.view_kind = ViewKind::Details;
                }
            }
        }

        self.grid_cell_context_menu(ui, &cell_resp);

        // Defer highlighting cells incase selection changes during layout
        if self.grid_entries_selection.contains(&self.grid_entry_i) ||
            ui.rect_contains_pointer(cell_resp.rect) && self.grid_entries_selection.is_empty() // Hover
        {
            self.grid_cell_strokes.push(cell_resp.rect);
        }
    }

    fn grid_cell_context_menu(&mut self, ui: &mut egui::Ui, cell_resp: &egui::Response) {
        let (single_open_memory, multi_open_memory) = match cell_resp.secondary_clicked() {
            true => match self.grid_entries_selection_kind {
                Some(SelectionKind::Multi) if self.grid_entries_selection.contains(&self.grid_entry_i) =>
                    (None, Some(egui::SetOpenCommand::Bool(true))),
                Some(SelectionKind::Multi) => {
                    self.grid_cell_tags_menu_multi_selection.clear();
                    self.grid_entries_selection.clear();
                    self.grid_entries_selection.insert(self.grid_entry_i);
                    self.grid_entries_selection_kind = Some(SelectionKind::Single);

                    (Some(egui::SetOpenCommand::Bool(true)), None)
                },
                Some(SelectionKind::Single) if self.grid_entries_selection.contains(&self.grid_entry_i) =>
                    (Some(egui::SetOpenCommand::Bool(true)), None),
                Some(SelectionKind::Single) => {
                    self.grid_entries_selection.clear();
                    self.grid_entries_selection.insert(self.grid_entry_i);

                    (Some(egui::SetOpenCommand::Bool(true)), None)
                },
                None => {
                    self.grid_entries_selection.insert(self.grid_entry_i);
                    self.grid_entries_selection_kind = Some(SelectionKind::Single);

                    (Some(egui::SetOpenCommand::Bool(true)), None)
                }
            },
            false => (None, None)
        };

        let close_behaviour = match cell_resp.clicked_elsewhere() &&
            cfg_select! { feature = "dev" => !self.dev.win_contains_pointer, _ => true }
        {
            true => egui::PopupCloseBehavior::CloseOnClickOutside,
            false => egui::PopupCloseBehavior::IgnoreClicks
        };

        let single_id = ui.make_persistent_id("single");
        let single_menu = egui::Popup::new(single_id, ui.ctx().clone(), egui::PopupAnchor::PointerFixed, cell_resp.layer_id)
            .kind(egui::PopupKind::Menu)
            .layout(egui::Layout::top_down_justified(egui::Align::Min))
            .style(menu_style)
            .gap(0.0)
            .open_memory(single_open_memory)
            .close_behavior(close_behaviour);

        #[cfg(feature = "dev")]
        shadow!(single_menu if self.dev.constrain_context_menu_pos => single_menu.at_position(self.dev.context_menu_infos.grid.pos.into()));

        let single_menu = single_menu
            .show(|ui| {
                self.grid_cell_image_submenu(ui);
                self.grid_cell_sort_name_submenu(ui);
                self.grid_cell_tags_submenus(ui);

                ui.separator();

                self.common_grid_submenus(ui);
            });

        #[cfg(feature = "dev")]
        if let Some(menu) = single_menu.as_ref() && self.dev.capture_context_menu_pos.take() {
            self.dev.context_menu_infos.grid.pos = menu.response.rect.min.into();
        }

        let multi_id = ui.make_persistent_id("multi");
        let multi_menu = egui::Popup::new(multi_id, ui.ctx().clone(), egui::PopupAnchor::PointerFixed, cell_resp.layer_id)
            .kind(egui::PopupKind::Menu)
            .layout(egui::Layout::top_down_justified(egui::Align::Min))
            .style(menu_style)
            .gap(0.0)
            .open_memory(multi_open_memory)
            .close_behavior(close_behaviour)
            .show(|ui| self.grid_cell_tags_submenus(ui));

        // Which menu is open?
        match single_menu.map(|_| single_id).or(multi_menu.map(|_| multi_id)) {
            Some(menu_id) => if self.grid_cell_context_menu_is_open.is_none_or(|saved_id| menu_id != saved_id) {
                // Menu is opening or changing cell
                self.visit_grid_cell_context_menu_text_edits(ClearingVisitor);
                self.visit_common_context_menu_text_edits(ClearingVisitor);
                self.grid_cell_context_menu_is_open = Some(menu_id);
            },
            // Menu was closed on this cell
            None => if self.grid_cell_context_menu_is_open.is_some_and(|saved_id| [single_id, multi_id].contains(&saved_id)) {
                // Remove selection
                if let Some(SelectionKind::Single) = self.grid_entries_selection_kind {
                    self.grid_entries_selection.remove(&self.grid_entry_i);
                }

                self.grid_cell_context_menu_is_open = None;
            }
        }
    }

    fn pick_image(&mut self, ui: &mut egui::Ui, pick_path: PathBuf) -> Res<()> {
        let grid_entry_info = &mut self.grid_entries[self.grid_entry_i];
        let grid_entry_stem = grid_entry_info.stem.as_ref();
        let pick_image_ext = pick_path.get_file_ext()?;

        let make_image_file_name = || -> Arc<str> {
            let image_file_name = concat_string!(grid_entry_stem, ".", pick_image_ext);
            let image_file_name: Arc<str> = Arc::from(image_file_name.as_str());

            image_file_name
        };

        let (new_image_file_name, remove_image_file_info) = match grid_entry_info.image_i {
            Some(image_i) => {
                let (old_image_file_name, old_image_info) = self.images.get_index_mut(image_i).unwrap();
                let exts_match = Path::new(old_image_file_name.as_ref()).get_file_ext()? == pick_image_ext;

                match &mut old_image_info.ref_count {
                    ref_count @ 2.. => { // Image is referenced by this entry + others
                        *ref_count -= 1;

                        if exts_match { // Make unqiue name - can't use existing as it's in use
                            let mut unique_image_file_name = String::new();
                            for i in *ref_count.. {
                                write!(unique_image_file_name, "{} ({}).{}", grid_entry_stem, i, pick_image_ext).unwrap();

                                let check_path = self.image_dirs.base.join(&unique_image_file_name);
                                if !check_path.try_exists()? {
                                    break
                                }

                                unique_image_file_name.clear();
                            }

                            (Arc::from(unique_image_file_name.as_str()), None)
                        } else {
                            (make_image_file_name(), None)
                        }
                    },
                    ref_count @ 1 =>  { // Image is referenced by this entry only
                        *ref_count -= 1;
                        reap_tex(old_image_info, &self.to_thanatos);

                        if exts_match { // Reuse prev name
                            (old_image_file_name.clone(), None)
                        } else {
                            let remove_image_file_info = RemoveImageFileInfo {
                                file_name: old_image_file_name.clone(),
                                file_locks: {
                                    let mut syncs_iter = old_image_info.syncs.iter();

                                    array::from_fn(|_| {
                                        let sync = syncs_iter.next().unwrap();

                                        sync.file_lock.clone()
                                    })
                                },
                                cancel: old_image_info.pipelines.remove.incr_with_check()
                            };

                            (make_image_file_name(), Some(remove_image_file_info))
                        }
                    },
                    _ => { // Image is tombstoned
                        old_image_info.pipelines.remove.incr(); // File might be in the process of being removed - cancel before ensuing copy

                        if exts_match {
                            (old_image_file_name.clone(), None)
                        } else {
                            (make_image_file_name(), None)
                        }
                    }
                }
            },
            None => (make_image_file_name(), None) // Entry doesn't reference an image - make new name
        };

        let new_image_info = ImageInfo {
            syncs: ImageSyncs::new(),
            ref_count: 1,
            ..default!()
        };
        let ferry_image_info = FerryImageInfo {
            image_file_name: new_image_file_name.clone(),
            grid_entry_i: self.grid_entry_i,
            op_syncs: new_image_info.get_pick_op_syncs_with_incr(),
            tex_ready: None
        };
        let ferry_images_info = FerryImagesInfo {
            ctx: ui,
            thread_pool: &self.thread_pool,
            image_dirs: self.image_dirs,
            base_image_kind: BaseImageKind::Picked { path: pick_path.clone() },
            grid_cell_extent: self.grid_cell_size.into(),
            details_cell_extent: self.details_cell_size.into(),
            grid_ship: self.charon_ship.clone(),
            details_ship: self.charon_ship.clone(),
            ferry_image_infos: vec![ferry_image_info],
            error_sx: self.error_sx.clone()
        };
        ferry_images(ferry_images_info);

        let base_image_path = self.image_dirs.base.join(new_image_file_name.as_ref());
        let image_dirs = self.image_dirs;
        let cancel_copy = new_image_info.pipelines.copy.incr_with_check();
        let base_sync = new_image_info.syncs.base.clone();

        let (image_i, _) = self.images.insert_full(
            new_image_file_name.clone(),
            new_image_info
        );
        grid_entry_info.image_i = Some(image_i);

        self.thread_pool.enqueue_high(move || {
            base_sync.file_lock.lock_scope(|_| {
                if cancel_copy.check(None).is_err() { return }

                fs::copy(&pick_path, &base_image_path).map_err(|err| ErrVar::FailedCopyFile { inner: err, path: pick_path })
                    .consume_or_else(|err| error!("{}: {}", module_path!(), err));
            });

            base_sync.file_ready.write_scope(|mut base_ready| {
                if cancel_copy.check(None).is_err() { return }

                base_ready.signal();
            });

            if let Some(remove) = remove_image_file_info {
                let paths = image_dirs.make_paths(&remove.file_name);

                for (file_lock, path) in remove.file_locks.iter().zip(paths) {
                    file_lock.lock_scope(|_| {
                        if remove.cancel.check(None).is_err() { return }

                        fs::remove_file(&path).map_err(|err| ErrVar::FailedRemoveFile { inner: err, path })
                            .unwrap_or_else(|err| error!("{}: {}", module_path!(), err));
                    });
                }
            }
        });

        Ok(())
    }

    fn remove_image(&mut self, image_i: usize) {
        let grid_entry_info = &mut self.grid_entries[self.grid_entry_i];
        grid_entry_info.image_i = None;

        let (image_file_name, image_info) = self.images.get_index_mut(image_i).unwrap();
        image_info.ref_count -= 1;

        if image_info.ref_count == 0 {
            reap_tex(image_info, &self.to_thanatos);

            let cancel = image_info.pipelines.incr_all_for_remove();
            image_info.syncs.signal_all();

            let mut syncs_iter = image_info.syncs.iter();
            let file_locks: [_; ImageSyncs::FIELD_COUNT] = array::from_fn(|_| {
                let sync = syncs_iter.next().unwrap();

                sync.file_lock.clone()
            });
            let paths = self.image_dirs.make_paths(image_file_name);

            self.thread_pool.enqueue_high(move || {
                for (file_lock, path) in file_locks.into_iter().zip(paths) {
                    file_lock.lock_scope(|_| {
                        if cancel.check(None).is_err() { return }

                        fs::remove_file(&path).map_err(|err| ErrVar::FailedRemoveFile { inner: err, path })
                            .unwrap_or_else(|err| error!("{}: {}", module_path!(), err));
                    });
                }
            });
        }
    }

    fn grid_cell_image_submenu(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("Image", |ui| {
            ui.set_min_width(SUBMENU_WIDTH_LRG);

            if ui.button("New").clicked() {
                let pick_image_file = rfd::FileDialog::new()
                    .add_filter("images", IMAGE_EXTS)
                    .pick_file();

                if let Some(path) = pick_image_file {
                    self.pick_image(ui, path).unwrap_or_else(|err| {
                        let msg = format!("failed to pick image: {}", err);
                        send_log_err_msg(&self.error_sx, msg);
                    });
                }

                self.close_ui_and_clear_grid_entries_selection(ui);
            }

            let image_i = self.grid_entries[self.grid_entry_i].image_i;
            if ui.add_enabled(image_i.is_some(), egui::Button::new("Remove")).clicked() {
                self.remove_image(image_i.unwrap());

                self.close_ui_and_clear_grid_entries_selection(ui);
            }
        });
    }

    fn grid_cell_sort_name_submenu(&mut self, ui: &mut egui::Ui) {
        let grid_entry_info = &mut self.grid_entries[self.grid_entry_i];

        let mut should_sort_grid_view = false;
        ui.menu_button("Sort name", |ui| {
            let mut sort_name_edit = egui::TextEdit::singleline(&mut self.sort_name_edit)
                .desired_width(SUBMENU_WIDTH_LRG)
                .hint_text(grid_entry_info.sort_name.as_deref().unwrap_or("New"))
                .show(ui);
            let sort_name_edit_resp = sort_name_edit.response;

            if sort_name_edit_resp.lost_focus() && enter_pressed(ui) {
                if !self.sort_name_edit.is_empty() {
                    grid_entry_info.sort_name = Some(Rc::from(self.sort_name_edit.as_str()));

                    self.sort_name_edit.clear();
                    should_sort_grid_view = true;
                }

                sort_name_edit_resp.request_focus();
            }

            if sort_name_edit_resp.double_clicked() &&
                self.sort_name_edit.is_empty() &&
                let Some(hint_text) = grid_entry_info.sort_name.as_ref()
            {
                self.sort_name_edit.push_str(hint_text.as_ref());

                // Move cursor to end
                let cursor_pos = egui::text::CCursor::new(self.sort_name_edit.chars().count());
                sort_name_edit.state.cursor.set_char_range(Some(egui::text::CCursorRange::one(cursor_pos)));
                sort_name_edit.state.store(ui, sort_name_edit_resp.id);
            }

            if grid_entry_info.sort_name.is_some() {
                ui.separator();

                if ui.button("Remove").clicked() {
                    grid_entry_info.sort_name = None;

                    self.sort_name_edit.clear();
                    should_sort_grid_view = true;
                }
            }
        });

        if should_sort_grid_view {
            self.sort_grid_view();

            self.close_ui_and_clear_grid_entries_selection(ui);
        }
    }

    fn grid_cell_tags_submenus(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("Tags", |ui| {
            // Add tag
            let new_tag_edit_resp = egui::TextEdit::singleline(&mut self.new_tag_edit)
                .desired_width(SUBMENU_WIDTH_LRG)
                .hint_text("New")
                .show(ui)
                .response;

            if new_tag_edit_resp.lost_focus() && enter_pressed(ui) {
                if !self.new_tag_edit.is_empty() {
                    if let Some(selection_kind) = self.grid_entries_selection_kind.as_ref() {
                        let tag_entry = self.tags.entry(Rc::from(self.new_tag_edit.as_str()));
                        match selection_kind {
                            SelectionKind::Single => tag_entry
                                .and_modify(|set| _ = set.insert(self.grid_entry_i))
                                .or_insert([self.grid_entry_i].into_iter().collect()),
                            SelectionKind::Multi => tag_entry
                                .and_modify(|set| set.extend(self.grid_entries_selection.iter()))
                                .or_insert(self.grid_entries_selection.iter().copied().collect())
                        };
                    }

                    self.new_tag_edit.clear();
                }

                new_tag_edit_resp.request_focus();
            }

            if let Some(kind) = self.grid_entries_selection_kind { match kind {
                SelectionKind::Single => self.grid_cell_single_selection_tags_submenu(ui),
                SelectionKind::Multi => self.grid_cell_multi_selection_tags_submenu(ui)
            } }
        });
    }

    fn grid_cell_single_selection_tags_submenu(&mut self, ui: &mut egui::Ui) {
        let mut handle_tag_checkbox = |ui: &mut egui::Ui, tag: &Rc<str>, set: &mut BTreeSet<usize>, tag_checked: bool| {
            match tag_checked {
                true => _ = set.insert(self.grid_entry_i),
                false => {
                    set.remove(&self.grid_entry_i);
                    if set.is_empty() {
                        self.tag_win_button_pending_tag_op = Some(PendingTagOp { tag: tag.clone(), op: TagOp::Remove });
                    }

                    let tag_is_active = self.active_tag.as_ref().is_some_and(|active_tag| active_tag == tag);
                    if tag_is_active {
                        self.grid_view_pending_op = match set.is_empty() {
                            true => Some(GridViewOp::Reset),
                            false => Some(GridViewOp::Refresh)
                        };

                        ui.close();
                    }
                }
            }
        };

        let mut separator_pending = true;
        for (tag, set) in self.tags.iter_mut() {
            if set.is_empty() { continue }

            if separator_pending.take() {
                ui.separator();
            }

            let mut tag_checked = set.contains(&self.grid_entry_i);
            let tag_checkbox_resp = ui.checkbox(&mut tag_checked, tag.as_ref());

            if tag_checkbox_resp.clicked() {
                handle_tag_checkbox(ui, tag, set, tag_checked);
            }
        }
    }

    fn grid_cell_multi_selection_tags_submenu(&mut self, ui: &mut egui::Ui) {
        struct Resps {
            add_button: egui::Response,
            remove_button: egui::Response
        }
        let mut tag_manipulation_button_resps = None::<Resps>;

        let mut tag_manipulation_buttons_pending = true;
        for (tag, set) in self.tags.iter() {
            if set.is_empty() { continue }

            if tag_manipulation_buttons_pending.take() {
                tag_manipulation_button_resps.or_insert_with(|| Resps {
                    add_button: ui.add_enabled(!self.grid_cell_tags_menu_multi_selection.is_empty(), egui::Button::new("Add")),
                    remove_button: ui.add_enabled(!self.grid_cell_tags_menu_multi_selection.is_empty(), egui::Button::new("Remove"))
                });

                ui.separator();
            }

            let mut tag_checked = self.grid_cell_tags_menu_multi_selection.contains(tag);
            let selected_entry_is_tagged = self.grid_entries_selection.iter().any(|grid_entry_i| set.contains(grid_entry_i));
            let indeterminate = !tag_checked && selected_entry_is_tagged;

            let tag_checkbox = egui::Checkbox::new(&mut tag_checked, tag.as_ref())
                .indeterminate(indeterminate);
            let tag_checkbox_resp = ui.add(tag_checkbox);

            if tag_checkbox_resp.clicked() {
                match tag_checked {
                    true => self.grid_cell_tags_menu_multi_selection.insert(tag.clone()),
                    false => self.grid_cell_tags_menu_multi_selection.remove(tag)
                };
            }
        }

        if let Some(resps) = tag_manipulation_button_resps.as_ref() {
            if resps.add_button.clicked() {
                for tag in self.grid_cell_tags_menu_multi_selection.drain() {
                    let set = self.tags.get_mut(&tag).unwrap();

                    set.extend(self.grid_entries_selection.iter());
                }
            }

            if resps.remove_button.clicked() {
                for tag in self.grid_cell_tags_menu_multi_selection.drain() {
                    let set = self.tags.get_mut(&tag).unwrap();

                    for grid_entry_i in self.grid_entries_selection.iter() {
                        set.remove(grid_entry_i);
                    }
                    if set.is_empty() {
                        self.tag_win_button_pending_tag_op = Some(PendingTagOp { tag: tag.clone(), op: TagOp::Remove });
                    }

                    let tag_is_active = self.active_tag.as_ref().is_some_and(|active_tag| active_tag == &tag);
                    if tag_is_active {
                        self.grid_view_pending_op = match set.is_empty() {
                            true => Some(GridViewOp::Reset),
                            false => Some(GridViewOp::Refresh)
                        };

                        ui.close();
                    }
                }
            }
        }
    }

    fn details_view(&mut self, ui: &mut egui::Ui) {
        set_separator_stroke(ui, SEPARATOR_STROKE_DEFAULT_GRAY);

        let image_info = get_image_info_from_grid_entry_mut(&mut self.images, &self.grid_entries, self.details_grid_entry_i);

        // Subdivisions
        let middle_subd_width = 2.0 * FRAME_INNER_MARGIN + SEPARATOR_WIDTH;
        let side_subd_width = (ui.available_width() - middle_subd_width).div_euclid(2.0).max(0.0);
        let subd_height = ui.available_height();

        let (total_alloc_rect,
            total_alloc_resp
        ) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());

        // Image
        let left_subd_rect = egui::Rect::from_min_max(
            total_alloc_rect.left_top(),
            total_alloc_rect.left_top() + [side_subd_width, subd_height].into()
        );
        let image_rect = egui::Rect::from_center_size(
            left_subd_rect.center(),
            self.details_cell_size
        );

        let image_scope = ui.scope_builder(egui::UiBuilder::new().max_rect(image_rect), |ui| {
            let details_state = image_info.map(|image_info| &mut image_info.states.details);
            let dir_name = self.grid_entries[self.details_grid_entry_i].stem.as_ref();

            match details_state {
                Some(details_state) => try_add_image(ui, details_state, dir_name, &self.poll_ready, None),
                None => alloc_paint_text_centered_margin(ui, dir_name)
            }
        });

        // Separator
        let middle_subd_rect = egui::Rect::from_min_max(
            left_subd_rect.right_top(),
            left_subd_rect.right_top() + [middle_subd_width, subd_height].into()
        );

        ui.scope_builder(egui::UiBuilder::new().max_rect(middle_subd_rect), |ui| {
            ui.with_layout(egui::Layout::centered_and_justified(egui::Direction::LeftToRight), |ui| {
                ui.separator();
            });
        });

        // Dir entries
        let right_subd_rect = egui::Rect::from_min_max(
            middle_subd_rect.right_top(),
            middle_subd_rect.right_top() + [side_subd_width, subd_height].into()
        );

        ui.scope_builder(egui::UiBuilder::new().max_rect(right_subd_rect), |ui| {
            egui::ScrollArea::vertical()
                .wheel_scroll_multiplier([1.0, self.ease_in_out_scroller.multiplier].into())
                .show(ui, |ui| {
                    let button_height = ui.spacing().interact_size.y;
                    let button_spacing = ui.spacing().item_spacing[1];
                    #[allow(clippy::cast_precision_loss)]
                    let button_count = self.details_dir_entries.len() as f32;
                    let buttons_height = button_count * (button_height + button_spacing);

                    let remaining_space = ui.available_height() - buttons_height;
                    let top_padding = remaining_space.div_euclid(2.0).max(0.0);

                    ui.with_layout(egui::Layout::top_down_justified(egui::Align::Center), |ui| {
                        ui.add_space(top_padding);

                        if self.details_dir_entries.is_empty() {
                            ui.take_available_space();
                        } else {
                            self.dir_entries(ui);
                        }
                    });
                });
        });

        self.details_context_menu(&total_alloc_resp, image_scope.inner);
    }

    fn dir_entries(&mut self, ui: &mut egui::Ui) {
        egui::Frame::group(ui.style())
            .stroke(egui::Stroke::NONE)
            .inner_margin(egui::Margin::ZERO)
            .show(ui, |ui| {
                let mut push_dir = None;

                for (i, dir_entry_info) in self.details_dir_entries.iter().enumerate() {
                    let resp = ui.button(dir_entry_info.stem.as_str());

                    if resp.hovered() {
                        self.details_hovered_dir_entry_i = i;
                    }

                    if resp.clicked() {
                        match dir_entry_info.file_kind {
                            FileKind::Dir => push_dir = Some(dir_entry_info.path.clone()),
                            FileKind::Manga => self.view_kind = ViewKind::InitManga { selected_details_dir_entry_i: i },
                            _ => {
                                let discord_activity_info = self.discord_enabled.then(|| self.make_discord_activity_info(dir_entry_info));

                                open_media(
                                    dir_entry_info.path.clone(),
                                    dir_entry_info.file_kind,
                                    self.maintain_sample_rate,
                                    self.override_glsl_shaders,
                                    discord_activity_info,
                                    self.discord_display_kind,
                                    self.error_sx.clone()
                                );
                            }
                        }
                    }
                }

                if let Some(dir) = push_dir {
                    self.push_dir(dir);
                }
            });
    }

    fn push_dir(&mut self, dir: PathBuf) {
        replace_dir_entries(&mut self.details_dir_entries, &dir);

        self.details_hovered_dir_entry_i = 0;
        self.details_levels.push(dir);
    }

    fn pop_dir(&mut self) -> bool {
        self.details_hovered_dir_entry_i = 0;

        if self.details_levels.is_empty() {
            return false
        }

        self.details_levels.pop();
        if self.details_levels.is_empty() {
            replace_dir_entries(&mut self.details_dir_entries, &self.grid_entries[self.details_grid_entry_i].path);
        } else {
            let dir = self.details_levels.last().unwrap();
            replace_dir_entries(&mut self.details_dir_entries, dir);
        }

        true
    }

    fn make_discord_activity_info(&self, dir_entry_info: &DirEntryInfo) -> config::DiscordActivityInfo {
        let grid_entry_info = &self.grid_entries[self.details_grid_entry_i];

        let details = match self.discord_details_edit.is_empty() {
            true => match self.discord_watching {
                Watching::TV => grid_entry_info.stem.to_string(),
                _ => dir_entry_info.stem.clone()
            },
            false => self.discord_details_edit.clone()
        };
        let state = (self.discord_watching == Watching::TV && grid_entry_info.file_kind == FileKind::Dir).then(|| {
            match self.discord_state_edit.is_empty() {
                true => dir_entry_info.stem.clone(),
                false => self.discord_state_edit.clone()
            }
        });

        config::DiscordActivityInfo {
            app_id: match self.discord_watching {
                Watching::Movie => self.discord_app_ids.movies.unwrap().to_string(), // App ID is Some when Discord is enabled
                Watching::TV => self.discord_app_ids.tv.unwrap().to_string(),
                Watching::Words => self.discord_app_ids.words.unwrap().to_string()
            },
            activity: config::DiscordActivity::Watching,
            details,
            state,
            large_image: match self.discord_watching {
                Watching::TV => Some(to_discord_asset_name(grid_entry_info.stem.as_ref())),
                _ => Some(to_discord_asset_name(dir_entry_info.stem.as_str()))
            }
        }
    }

    fn details_context_menu(&mut self, total_alloc_resp: &egui::Response, image_scope_resp: egui::Response) {
        let close_behaviour = match total_alloc_resp.union(image_scope_resp).clicked() &&
            cfg_select! { feature = "dev" => !self.dev.win_contains_pointer, _ => true }
        {
            true => egui::PopupCloseBehavior::CloseOnClickOutside,
            false => egui::PopupCloseBehavior::IgnoreClicks
        };

        let menu = egui::Popup::context_menu(total_alloc_resp)
            .style(menu_style)
            .close_behavior(close_behaviour);

        #[cfg(feature = "dev")]
        shadow!(menu if self.dev.constrain_context_menu_pos => menu.at_position(self.dev.context_menu_infos.details.pos.into()));

        #[cfg_attr(not(feature = "dev"), allow(unused_variables))]
        let menu = menu.show(|ui| {
            ui.add_enabled_ui(!self.details_dir_entries.is_empty(), |ui| {
                ui.checkbox(&mut self.maintain_sample_rate, "Maintain sample rate");
                ui.add_enabled(self.enable_override_glsl_shaders_checkbox, egui::Checkbox::new(&mut self.override_glsl_shaders, "Override GLSL shaders"));
                ui.menu_button("Discord Rich Presence", |ui| self.discord_rich_presence_submenu(ui));
            });

            ui.separator();

            self.display_submenu_common(ui);

            ui.separator();

            exit_button(ui);
        });

        if let Some(menu) = menu.as_ref() {
            if !self.details_context_menu_is_open {
                self.visit_details_context_menu_text_edits(ClearingVisitor);
                self.visit_common_context_menu_text_edits(ClearingVisitor);
            }

            #[cfg(feature = "dev")]
            if self.dev.capture_context_menu_pos.take() {
                self.dev.context_menu_infos.details.pos = menu.response.rect.min.into();
            }
        }

        self.details_context_menu_is_open = menu.is_some();
    }

    fn discord_rich_presence_submenu(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let can_enable_discord = match self.discord_watching {
                Watching::Movie => self.discord_app_ids.movies.is_some(),
                Watching::TV => self.discord_app_ids.tv.is_some(),
                Watching::Words => self.discord_app_ids.words.is_some()
            };
            self.discord_enabled &= can_enable_discord;

            ui.add_enabled(can_enable_discord, egui::Checkbox::new(&mut self.discord_enabled, "Enable"));

            ui.separator();

            if ui.add_enabled(self.discord_app_ids.tv.is_some(), egui::RadioButton::new(self.discord_watching == Watching::TV, "TV")).clicked() {
                self.discord_watching = Watching::TV;
            }
            if ui.add_enabled(self.discord_app_ids.movies.is_some(), egui::RadioButton::new(self.discord_watching == Watching::Movie, "Movie")).clicked() {
                self.discord_watching = Watching::Movie;
            }
            if ui.add_enabled(self.discord_app_ids.words.is_some(), egui::RadioButton::new(self.discord_watching == Watching::Words, "Words")).clicked() {
                self.discord_watching = Watching::Words;
            }
        });

        ui.shrink_width_to_current();

        let grid = egui::Grid::new("grid").num_columns(2);
        grid.show(ui, |ui| {
            ui.label("Details");

            let grid_entry_info = &self.grid_entries[self.details_grid_entry_i];
            let dir_entry_info = &self.details_dir_entries[self.details_hovered_dir_entry_i];

            let mut details_text = TextEditBufsView {
                edit: &mut self.discord_details_edit,
                display: match self.discord_watching {
                    Watching::TV => grid_entry_info.stem.as_ref(),
                    _ => dir_entry_info.stem.as_str()
                }
            };
            let details_edit_resp = egui::TextEdit::singleline(details_text.edit)
                .hint_text(details_text.display)
                .show(ui)
                .response
                .response;

            details_text.check_reify(ui, details_edit_resp.ref_into());

            ui.end_row();

            if self.discord_watching == Watching::TV && grid_entry_info.file_kind == FileKind::Dir {
                ui.label("State");

                let mut state_text = TextEditBufsView {
                    edit: &mut self.discord_state_edit,
                    display: dir_entry_info.stem.as_str()
                };
                let state_text_edit_resp = egui::TextEdit::singleline(state_text.edit)
                    .hint_text(state_text.display)
                    .show(ui)
                    .response
                    .response;

                state_text.check_reify(ui, state_text_edit_resp.ref_into());

                ui.end_row();
            }
        });
    }
}

fn make_native_options(viewport: egui::ViewportBuilder, vulkan_backend_options: wgpu::VulkanBackendOptions) -> eframe::NativeOptions {
    let mut wgpu_setup_create_new = egui_wgpu::WgpuSetupCreateNew::without_display_handle();
    wgpu_setup_create_new.instance_descriptor.backends = wgpu::Backends::VULKAN;
    wgpu_setup_create_new.instance_descriptor.backend_options = wgpu::BackendOptions {
        vulkan: vulkan_backend_options,
        ..default!()
    };
    wgpu_setup_create_new.instance_descriptor.flags = wgpu::InstanceFlags::empty();
    wgpu_setup_create_new.device_descriptor = Arc::new(|_| {
        wgpu::DeviceDescriptor {
            required_limits: wgpu::Limits {
                max_texture_dimension_2d: 8192,
                max_immediate_size: 32,
                ..default!()
            },
            required_features: wgpu::Features::IMMEDIATES,
            ..default!()
        }
    });
    let wgpu_setup = egui_wgpu::WgpuSetup::CreateNew(wgpu_setup_create_new);
    let wgpu_options = egui_wgpu::WgpuConfiguration {
        surface: egui_wgpu::SurfaceConfig {
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: Some(1)
        },
        wgpu_setup,
        ..default!()
    };

    eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Wgpu,
        wgpu_options,
        ..default!()
    }
}

pub fn begin(kind: GuiKind) -> Res<(), { loc_var!(Gui) }> {
    let icon_data = eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon.png"))?;
    let mut viewport = egui::ViewportBuilder::default()
        .with_icon(icon_data);

    let (native_options, media_browser_prep) = match kind {
        GuiKind::Info { .. } => {
            let vulkan_backend_options = wgpu::VulkanBackendOptions {
                swapchain_kind: wgpu::VulkanSwapchainKind::DxgiFromHwnd,
                ..default!()
            };

            (make_native_options(viewport, vulkan_backend_options), None)
        },
        GuiKind::MediaBrowser => {
            let current_exe_dir = CURRENT_EXE_DIR.get().unwrap();
            let base_images_dir = current_exe_dir.join("images");
            let grid_images_dir = base_images_dir.join("grid");
            let details_images_dir = base_images_dir.join("details");
            let image_dirs = ImageDirs {
                base: base_images_dir,
                grid: grid_images_dir,
                details: details_images_dir
            };
            let image_dirs = Box::leak(Box::new(image_dirs));

            let cache_path = image_dirs.base.join("cache").with_extension("json");
            let cache = cache::import(&cache_path)?;

            if cache.enable_fullscreen {
                viewport = viewport.with_decorations(true);
                viewport = viewport.with_fullscreen(true);
            } else if let Some(extent) = cache.window_inner_extent {
                viewport = viewport.with_decorations(cache.enable_decorations);
                viewport = viewport.with_inner_size(extent);
            }

            let vulkan_backend_options = wgpu::VulkanBackendOptions {
                swapchain_kind: match cache.swapchain_kind {
                    SwapchainKind::Native => wgpu::VulkanSwapchainKind::Native,
                    SwapchainKind::Dxgi => wgpu::VulkanSwapchainKind::DxgiFromHwnd
                },
                ..default!()
            };

            let prep = Some((image_dirs, cache_path, cache));

            (make_native_options(viewport, vulkan_backend_options), prep)
        }
    };

    eframe::run_native(
        "Ogos",
        native_options,
        Box::new(|cctx| {
            // Match window background to egui
            let window = cctx.winit_window().unwrap();
            if let RawWindowHandle::Win32(hnd) = window.window_handle().unwrap().as_raw() {
                fix_background_brush(hnd);
            }

            cctx.egui_ctx.options_mut(|options| options.reduce_texture_memory = true);
            cctx.egui_ctx.set_pixels_per_point(1.0);
            cctx.egui_ctx.replace_widget_theme::<TextEditStyle>(TextEditAlign);
            cctx.egui_ctx.global_style_mut(|style| {
                let factor = 1.5;

                style.spacing.interact_size = (style.spacing.interact_size * factor).round();
                style.spacing.item_spacing = (style.spacing.item_spacing * factor).round();
                style.spacing.icon_spacing = (style.spacing.icon_spacing * factor).round();
                style.spacing.icon_width = (style.spacing.icon_width * factor).round();
                style.spacing.icon_width_inner = (style.spacing.icon_width_inner * factor).round();

                style.visuals.widgets.active.corner_radius = egui::CornerRadius::same(3);
                style.visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(3);
                style.visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(3);
                style.visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(3);

                style.visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1., SEPARATOR_STROKE_BRIGHT_GRAY);

                for font_id in style.text_styles.values_mut() {
                    font_id.size = (font_id.size * factor).round();
                }
            });

            let app: Box<dyn eframe::App> = match kind {
                GuiKind::Info { msg } => {
                    cctx.egui_ctx.global_style_mut(|style| style.wrap_mode = Some(egui::TextWrapMode::Wrap));

                    Box::new(Info::new(msg))
                },
                GuiKind::MediaBrowser => {
                    let (image_dirs, cache_path, cache) = media_browser_prep.unwrap();

                    let monitor = window.current_monitor().unwrap();
                    let screen_extent: Extent2d = monitor.size().into();
                    let window_outer_extent: Extent2d = window.outer_size().into();
                    let window_inner_extent: Extent2dF = window.inner_size().into();

                    if cache.center_window && !cache.enable_fullscreen {
                        let pos = window_outer_extent.center_on(screen_extent);
                        window.set_outer_position(pos.into_::<winit::dpi::PhysicalPosition<i32>>());
                    }

                    let media_browser_info = MediaBrowserInfo {
                        ctx: &cctx.egui_ctx,
                        wgpu: cctx.wgpu_render_state.as_ref().unwrap(),
                        window: window.clone(),
                        window_inner_extent,
                        image_dirs,
                        cache_path,
                        cache
                    };
                    Box::new(MediaBrowser::new(media_browser_info)?)
                }
            };

            Ok(app)
        })
    )?;

    Ok(())
}
