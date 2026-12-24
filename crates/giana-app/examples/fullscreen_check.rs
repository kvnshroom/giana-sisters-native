//! Switches a window to fullscreen and back on a real display, and fails if it does not cover the display (used by the CI
//! on Windows). It also prints what the exclusive mode, which the game does not use on Windows, does there.

use giana_app::{display, fullscreen};
use sdl2::video::{FullscreenType, Window};
use std::time::Duration;

fn settle(canvas: &mut sdl2::render::Canvas<Window>, events: &mut sdl2::EventPump) {
    for _ in 0..30 {
        for _ in events.poll_iter() {}
        canvas.clear();
        canvas.present();
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn report(what: &str, canvas: &sdl2::render::Canvas<Window>) -> bool {
    let w = canvas.window();
    let bounds = w.display_index().and_then(|i| w.subsystem().display_bounds(i));
    let covers = fullscreen::covers_display(w);
    println!("{what}: covers {covers}, at {:?}, size {:?}, picture {:?}, display {bounds:?}, state {:?}", w.position(), w.size(), canvas.output_size(), w.fullscreen_state());
    covers
}

fn main() -> Result<(), String> {
    let sdl = sdl2::init()?;
    let video = sdl.video()?;
    if cfg!(windows) {
        sdl2::hint::set("SDL_RENDER_DRIVER", "direct3d11");
    }
    let (w, h) = fullscreen::WINDOW_SIZE;
    let window = video.window("fullscreen check", w, h).position_centered().resizable().build().map_err(|e| e.to_string())?;
    let mut canvas = window.into_canvas().present_vsync().build().map_err(|e| e.to_string())?;
    let mut events = sdl.event_pump()?;
    println!("video {}, renderer {}", video.current_video_driver(), canvas.info().name);
    settle(&mut canvas, &mut events);
    let mut failed = report("window", &canvas);

    for round in 1..=2 {
        fullscreen::set(canvas.window_mut(), FullscreenType::Desktop)?;
        settle(&mut canvas, &mut events);
        failed |= !report(&format!("fullscreen {round}"), &canvas) || !fullscreen::is_on(canvas.window());
        fullscreen::set(canvas.window_mut(), FullscreenType::Off)?;
        settle(&mut canvas, &mut events);
        failed |= report(&format!("window again {round}"), &canvas) || fullscreen::is_on(canvas.window());
    }

    canvas.window_mut().maximize();
    settle(&mut canvas, &mut events);
    fullscreen::cover_display(canvas.window_mut())?;
    settle(&mut canvas, &mut events);
    failed |= !report("without borders", &canvas) || !fullscreen::is_on(canvas.window());
    fullscreen::set(canvas.window_mut(), FullscreenType::Off)?;
    settle(&mut canvas, &mut events);
    failed |= report("window at the end", &canvas) || fullscreen::is_on(canvas.window());

    let index = canvas.window().display_index()?;
    let modes: Vec<_> = (0..video.num_display_modes(index)?).filter_map(|i| video.display_mode(index, i).ok()).collect();
    let desktop = video.desktop_display_mode(index)?;
    let list: Vec<display::Mode> = modes.iter().map(|m| (m.w, m.h, m.refresh_rate)).collect();
    println!("desktop {desktop:?}, {} modes, for 50 Hz: {:?}", modes.len(), display::pick_mode(&list, (desktop.w, desktop.h)).map(|(i, _)| list[i]));
    let other = modes.iter().find(|m| (m.w, m.h) != (desktop.w, desktop.h) && m.w >= 640);
    if let Some(&m) = other {
        println!("exclusive {m:?}: {:?}, {:?}", canvas.window_mut().set_display_mode(Some(m)), canvas.window_mut().set_fullscreen(FullscreenType::True));
        settle(&mut canvas, &mut events);
        report("exclusive (for information)", &canvas);
        let _ = canvas.window_mut().set_fullscreen(FullscreenType::Off);
    }
    if failed {
        return Err("the window does not switch to fullscreen and back".into());
    }
    println!("fullscreen check: ok");
    Ok(())
}
