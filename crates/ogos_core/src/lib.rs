use derive_more::*;
use eframe::egui;
use once_cell::sync::*;
use serde::*;
use std::{
    array,
    borrow::*,
    fmt::{self, Display, Formatter},
    ops::*,
    path::*,
    process::*
};
use windows::Win32::Foundation::*;
use zune_png::zune_core::colorspace::*;

pub static CURRENT_EXE_DIR: OnceCell<PathBuf> = OnceCell::new();
pub static CURRENT_EXE_FILE_NAME: OnceCell<String> = OnceCell::new();

#[macro_export]
macro_rules! default {
    () => {
        std::default::Default::default()
    };
}
#[macro_export]
macro_rules! _elapsed {
    ($id:expr, $body:expr) => {
        let begin = std::time::Instant::now();

        $body

        if begin.elapsed().as_micros() > 10 {
            info!("elapsed: {}: {}", $id, begin.elapsed().as_micros());
        }
    };
}
#[macro_export]
macro_rules! into {
    () => {
        |x| x.into()
    };
}
#[macro_export]
macro_rules! invoke {
    (-> $res:ty { $($body:tt)* }) => {
        (|| -> $res {
            $($body)*
        })()
    };

    ($($body:tt)*) => {
        (|| {
            $($body)*
        })()
    };
}
#[macro_export]
/// Be careful - if the body returns early, the taken value won't be written back.
macro_rules! loan {
    ($($src:tt).+ as $taken:ident => $body:tt) => {
        {
            let $taken = std::mem::take(&mut $($src).+);

            $body

            $($src).+ = $taken;
        }
    };

    ($($src:tt).+ as mut $taken:ident => $body:tt) => {
        {
            let mut $taken = std::mem::take(&mut $($src).+);

            $body

            $($src).+ = $taken;
        }
    };
}
#[macro_export]
macro_rules! none {
    () => {
        None::none()
    };
}
#[macro_export]
macro_rules! now {
    () => {
        std::time::Instant::now()
    };
}
#[macro_export]
macro_rules! shadow {
    ($src:ident if $cond:expr => $dst:expr) => {
        let $src = if $cond {
            $dst
        } else {
            $src
        };
    };

    ($src:ident if let $pat:pat = $val:expr => $dst:expr) => {
        let $src = if let $pat = $val {
            $dst
        } else {
            $src
        };
    };
}

#[repr(transparent)]
#[derive(IntoIterator)]
pub struct Arr<T, const N: usize>(pub [T; N]);
impl<T, const N: usize> Arr<T, N> {
    pub fn map<F, U>(self, f: F) -> Arr<U, N> where
        F: FnMut(T) -> U
    {
        let inner = self.0.map(f);

        Arr(inner)
    }

    pub fn zip2<U>(self, other: Arr<U, N>) -> Arr<(T, U), N> {
        let mut t_iter = self.0.into_iter();
        let mut u_iter = other.0.into_iter();

        let inner = array::from_fn(|_| {
            (t_iter.next().unwrap(), u_iter.next().unwrap())
        });

        Arr(inner)
    }

    pub fn zip3<U, V>(self, second: Arr<U, N>, third: Arr<V, N>) -> Arr<(T, U, V), N> {
        let mut t_iter = self.0.into_iter();
        let mut u_iter = second.0.into_iter();
        let mut v_iter = third.0.into_iter();

        let inner = array::from_fn(|_| {
            (t_iter.next().unwrap(), u_iter.next().unwrap(), v_iter.next().unwrap())
        });

        Arr(inner)
    }

    pub fn zip2_ref<U>(self, other: &Arr<U, N>) -> Arr<(T, &U), N> {
        let mut t_iter = self.0.into_iter();
        let mut u_iter = other.0.iter();

        let inner = array::from_fn(|_| {
            (t_iter.next().unwrap(), u_iter.next().unwrap())
        });

        Arr(inner)
    }
}
impl<T> Arr<T, 1> {
    pub fn lone(&self) -> &T {
        &self.0[0]
    }
}
impl<T> Arr<T, 2> {
    pub fn width(&self) -> &T {
        &self.0[0]
    }

    pub fn height(&self) -> &T {
        &self.0[1]
    }
}
impl<T> Deref for Arr<T, 1> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0[0]
    }
}
impl<T> From<&T> for &Arr<T, 1> {
    fn from(value: &T) -> Self {
        unsafe { // Self must be repr(transparent)
            let src = value as *const T;
            let dst = src.cast();

            &*dst
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Extent2d {
    pub width: i32,
    pub height: i32
}
impl Extent2d {
    pub fn center_on(&self, other: Self) -> Pos2d {
        Pos2d {
            x: (other.width - self.width) / 2,
            y: (other.height - self.height) / 2
        }
    }

    pub fn into_rect(self) -> RECT {
        RECT {
            left: 0,
            top: 0,
            right: self.width,
            bottom: self.height
        }
    }
}
impl Display for Extent2d {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}", self.width, self.height)
    }
}
impl From<winit::dpi::PhysicalSize<u32>> for Extent2d {
    fn from(value: winit::dpi::PhysicalSize<u32>) -> Self {
        Self {
            width: value.width as i32,
            height: value.height as i32
        }
    }
}
impl From<Extent2d> for RECT {
    fn from(value: Extent2d) -> Self {
        Self {
            left: 0,
            top: 0,
            right: value.width,
            bottom: value.height
        }
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq)]
#[serde(from = "[u32; 2]", into = "[u32; 2]")]
pub struct Extent2dU {
    pub width: u32,
    pub height: u32
}
impl Extent2dU {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height
        }
    }

    pub fn width_f32(&self) -> f32 {
        self.width as f32
    }

    pub fn height_f32(&self) -> f32 {
        self.height as f32
    }
}
impl From<[u32; 2]> for Extent2dU {
    fn from(value: [u32; 2]) -> Self {
        Self {
            width: value[0],
            height: value[1]
        }
    }
}
impl From<Extent2dU> for [u32; 2] {
    fn from(value: Extent2dU) -> Self {
        [value.width, value.height]
    }
}
impl From<Extent2dU> for egui::Vec2 {
    fn from(value: Extent2dU) -> Self {
        egui::vec2(value.width as f32, value.height as f32)
    }
}

#[derive(Clone, Copy, Default)]
pub struct Pos2d {
    pub x: i32,
    pub y: i32
}
impl From<Pos2d> for winit::dpi::PhysicalPosition<i32> {
    fn from(value: Pos2d) -> Self {
        Self {
            x: value.x,
            y: value.y
        }
    }
}

#[derive(Debug)]
pub enum Displayer<'a, T> {
    Borrowed(&'a T),
    Owned(T)
}
impl<T> Deref for Displayer<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(t) => t,
            Self::Owned(t) => t
        }
    }
}
impl Display for Displayer<'_, Command> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        fmt_command(self, f)
    }
}
impl Display for Displayer<'_, &mut Command> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        fmt_command(self, f)
    }
}
impl Display for Displayer<'_, HWND> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{:p}", self.0)
    }
}
impl<T> Display for Displayer<'_, Option<T>> where
    T: Display
{
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self.as_ref() {
            Some(v) => write!(f, "{}", v),
            None => write!(f, "<None>")
        }
    }
}
impl Display for Displayer<'_, RECT> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{{{}, {}, {}, {}}}{{{}, {}}}", self.left, self.top, self.right, self.bottom, self.width(), self.height())
    }
}
impl<T> Display for Displayer<'_, Vec<T>> where
    T: Display
{
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let mut iter = self.iter();

        write!(f, "[")?;
        if let Some(v) = iter.next() {
            write!(f, "{}", v)?;
        }
        for v in iter {
            write!(f, ", {}", v)?;
        }
        write!(f, "]")?;

        Ok(())
    }
}
impl Display for Displayer<'_, ColorSpace> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self.deref() {
            ColorSpace::RGB => write!(f, "RGB"),
            ColorSpace::RGBA => write!(f, "RGBA"),
            ColorSpace::YCbCr => write!(f, "YCbCr"),
            ColorSpace::Luma => write!(f, "Luma"),
            ColorSpace::LumaA => write!(f, "LumaA"),
            ColorSpace::YCCK => write!(f, "YCCK"),
            ColorSpace::CMYK => write!(f, "CMYK"),
            ColorSpace::BGR => write!(f, "BGR"),
            ColorSpace::BGRA => write!(f, "BGRA"),
            ColorSpace::Unknown => write!(f, "Unknown"),
            ColorSpace::ARGB => write!(f, "ARGB"),
            ColorSpace::HSL => write!(f, "HSL"),
            ColorSpace::HSV => write!(f, "HSV"),
            ColorSpace::MultiBand(non_zero) => write!(f, "MultiBand({})", non_zero),
            _ => write!(f, "Reserved")
        }
    }
}
fn fmt_command(cmd: &Command, f: &mut Formatter<'_>) -> fmt::Result {
    let program = cmd.get_program().display();

    write!(f, "\"{}\"", program)?;
    for arg in cmd.get_args() {
        write!(f, " \"{}\"", arg.display())?;
    }

    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FileKind {
    Dir,
    Image,
    Junction,
    Manga,
    Vid,
    Other,
    Unknown
}

pub trait AsDisplay {
    fn as_display(&self) -> Displayer<'_, Self> where
        Self: Sized;
}
impl<T> AsDisplay for T {
    fn as_display(&self) -> Displayer<'_, Self> {
        Displayer::Borrowed(self)
    }
}

pub trait AsStaticCowPath {
    fn as_static_cow_path(&'static self) -> Cow<'static, Path>;
}
impl AsStaticCowPath for str {
    fn as_static_cow_path(&'static self) -> Cow<'static, Path> {
        Path::new(self).into()
    }
}

pub trait Into_<F> {
    fn into_<T: From<F>>(self) -> T;
}
impl<F> Into_<F> for F {
    fn into_<T: From<F>>(self) -> T {
        T::from(self)
    }
}

pub trait None {
    fn none() -> Self;
}

pub trait OptionExt<T> {
    fn or_insert_with<F>(&mut self, f: F) where
        F: FnOnce() -> T;
}
impl<T> OptionExt<T> for Option<T> {
    fn or_insert_with<F>(&mut self, f: F) where
        F: FnOnce() -> T
    {
        _ = self.get_or_insert_with(f);
    }
}

pub trait RectExt {
    fn height(&self) -> i32;
    fn width(&self) -> i32;
}
impl RectExt for RECT {
    fn height(&self) -> i32 {
        self.bottom - self.top
    }

    fn width(&self) -> i32 {
        self.right - self.left
    }
}

pub trait RefInto<'a> {
    fn ref_into<U>(&'a self) -> U where
        U: From<&'a Self>;
}
impl<'a, T> RefInto<'a> for T {
    fn ref_into<U>(&'a self) -> U where
        U: From<&'a Self>
    {
        self.into()
    }
}

pub trait ResultExt<T, E> {
    fn consume_or_else<F>(self, op: F) where
        F: FnOnce(E);
}

impl<T, E> ResultExt<T, E> for Result<T, E> {
    fn consume_or_else<F>(self, op: F) where
        F: FnOnce(E)
    {
        if let Err(err) = self {
            op(err);
        }
    }
}
