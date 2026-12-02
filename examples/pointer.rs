//! A mouse for the tests: reads `move X Y`, `click`, `down`, `up`, `drag X Y`,
//! `wheel N` from the standard input. WIDTH HEIGHT of the screen.

use std::io::BufRead;
use std::time::{Duration, Instant};

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_pointer, wl_registry, wl_seat};
use wayland_client::{delegate_noop, Connection, Dispatch, QueueHandle};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

struct State;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(State: ignore wl_seat::WlSeat);
delegate_noop!(State: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(State: ignore ZwlrVirtualPointerV1);

const LEFT: u32 = 0x110;
const RIGHT: u32 = 0x111;
const MIDDLE: u32 = 0x112;

fn main() -> anyhow::Result<()> {
    let size: Vec<u32> = std::env::args().skip(1).flat_map(|a| a.parse()).collect();
    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection)?;
    let handle = queue.handle();
    let manager: ZwlrVirtualPointerManagerV1 = globals.bind(&handle, 1..=2, ())?;
    let pointer = manager.create_virtual_pointer(None, &handle, ());
    let started = Instant::now();
    let now = || started.elapsed().as_millis() as u32;
    let button = |code, state| {
        pointer.button(now(), code, state);
        pointer.frame();
    };
    let to = |x: u32, y: u32| {
        pointer.motion_absolute(now(), x, y, size[0], size[1]);
        pointer.frame();
    };
    let mut at = (0, 0);
    queue.roundtrip(&mut State)?;
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let words: Vec<&str> = line.split_whitespace().collect();
        let number = |i: usize| {
            words
                .get(i)
                .and_then(|w| w.parse::<i32>().ok())
                .unwrap_or(0)
        };
        let place = (number(1).max(0) as u32, number(2).max(0) as u32);
        // `click`, `down` and `up` take `right` or `middle`; the left one otherwise.
        let code = match words.get(1).copied() {
            Some("right") => RIGHT,
            Some("middle") => MIDDLE,
            _ => LEFT,
        };
        match words.first().copied() {
            Some("move") => {
                at = place;
                to(at.0, at.1);
            }
            Some("click") => {
                button(code, wl_pointer::ButtonState::Pressed);
                queue.roundtrip(&mut State)?;
                std::thread::sleep(Duration::from_millis(60));
                button(code, wl_pointer::ButtonState::Released);
            }
            Some("down") => button(code, wl_pointer::ButtonState::Pressed),
            Some("up") => button(code, wl_pointer::ButtonState::Released),
            Some("drag") => {
                let lerp = |a: u32, b: u32, i: u32| (a * (20 - i) + b * i) / 20;
                for i in 1..=20 {
                    to(lerp(at.0, place.0, i), lerp(at.1, place.1, i));
                    queue.roundtrip(&mut State)?;
                    std::thread::sleep(Duration::from_millis(15));
                }
                at = place;
            }
            Some("wheel") => {
                for _ in 0..number(1).unsigned_abs() {
                    pointer.axis(
                        now(),
                        wl_pointer::Axis::VerticalScroll,
                        15.0 * f64::from(number(1).signum()),
                    );
                    pointer.frame();
                    queue.roundtrip(&mut State)?;
                    std::thread::sleep(Duration::from_millis(30));
                }
            }
            _ => {}
        }
        queue.roundtrip(&mut State)?;
    }
    Ok(())
}
