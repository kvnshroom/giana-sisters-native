//! Switching the window to fullscreen and back.
//!
//! SDL can report success although the window stayed as it was: on Windows it ignores what the system answers, and an
//! exclusive mode it no longer finds puts the window back without an error. So on Windows the game only uses the borderless
//! fullscreen at the desktop's own mode, looks at the window afterwards, and makes it cover the display itself if it does not.

use crate::display;
use giana_render::framebuffer::{HEIGHT, WIDTH};
use sdl2::rect::Rect;
use sdl2::sys::SDL_WindowFlags;
use sdl2::video::{FullscreenType, Window, WindowPos};

/// The size of the window in window mode at the start.
pub const WINDOW_SIZE: (u32, u32) = ((WIDTH * 3) as u32, (HEIGHT * 3) as u32);

/// Whether the display may be switched to another mode for the fullscreen.
pub const EXCLUSIVE: bool = !cfg!(windows);

fn has(window: &Window, flag: SDL_WindowFlags) -> bool {
    window.window_flags() & flag as u32 != 0
}

/// Whether the borders were taken off by `cover_display`. The game's window has them in every other case.
fn is_borderless(window: &Window) -> bool {
    has(window, SDL_WindowFlags::SDL_WINDOW_BORDERLESS)
}

fn bounds(window: &Window) -> Result<Rect, String> {
    window.display_index().and_then(|i| window.subsystem().display_bounds(i))
}

pub fn is_on(window: &Window) -> bool {
    window.fullscreen_state() != FullscreenType::Off || is_borderless(window)
}

/// Change the mode of the window. On Windows the result is checked, elsewhere the change may still be under way.
pub fn set(window: &mut Window, mode: FullscreenType) -> Result<(), String> {
    if is_borderless(window) {
        if mode != FullscreenType::Off {
            return Ok(());
        }
        let ((w, h), display) = (WINDOW_SIZE, bounds(window));
        window.set_bordered(true);
        let _ = window.set_size(w, h);
        // `Centered` would be the first display
        if let Ok(b) = display {
            let (x, y) = (b.x() + (b.width() as i32 - w as i32) / 2, b.y() + (b.height() as i32 - h as i32) / 2);
            window.set_position(WindowPos::Positioned(x), WindowPos::Positioned(y));
        }
    }
    let result = window.set_fullscreen(mode);
    // SDL makes a minimized window fullscreen when it comes back
    if mode == FullscreenType::Off || !cfg!(windows) || has(window, SDL_WindowFlags::SDL_WINDOW_MINIMIZED) || covers_display(window) {
        return result;
    }
    eprintln!("giana-app: the window did not become fullscreen ({result:?}), using a window without borders");
    cover_display(window)
}

/// Whether the window covers the display it is on.
pub fn covers_display(window: &Window) -> bool {
    bounds(window).is_ok_and(|b| {
        let ((x, y), (w, h)) = (window.position(), window.size());
        display::covers((x, y, w as i32, h as i32), (b.x(), b.y(), b.width() as i32, b.height() as i32))
    })
}

/// Fullscreen without SDL's fullscreen: a window without borders that is as big as the display.
pub fn cover_display(window: &mut Window) -> Result<(), String> {
    // before the window moves
    let display = bounds(window);
    window.set_fullscreen(FullscreenType::Off)?;
    let display = display?;
    // a maximized window ignores a new size
    window.restore();
    window.set_bordered(false);
    window.set_position(WindowPos::Positioned(display.x()), WindowPos::Positioned(display.y()));
    window.set_size(display.width(), display.height()).map_err(|e| e.to_string())?;
    window.raise();
    Ok(())
}
