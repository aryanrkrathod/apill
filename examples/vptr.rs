//! Test helper: a virtual pointer driven by a tiny script, e.g.
//!   vptr "sleep 800" "move 640 705" "press" "move 40 360" "release"
use wayland_client::{
    globals::{registry_queue_init, GlobalListContents},
    protocol::{wl_pointer::ButtonState, wl_registry, wl_seat},
    Connection, Dispatch, QueueHandle,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1, zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

struct S;
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for S {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_seat::WlSeat, ()> for S {
    fn event(_: &mut Self, _: &wl_seat::WlSeat, _: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<ZwlrVirtualPointerManagerV1, ()> for S {
    fn event(_: &mut Self, _: &ZwlrVirtualPointerManagerV1, _: <ZwlrVirtualPointerManagerV1 as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<ZwlrVirtualPointerV1, ()> for S {
    fn event(_: &mut Self, _: &ZwlrVirtualPointerV1, _: <ZwlrVirtualPointerV1 as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

fn main() {
    let conn = Connection::connect_to_env().unwrap();
    let (g, mut q) = registry_queue_init::<S>(&conn).unwrap();
    let qh = q.handle();
    let mgr: ZwlrVirtualPointerManagerV1 = g.bind(&qh, 1..=2, ()).unwrap();
    let seat: wl_seat::WlSeat = g.bind(&qh, 1..=1, ()).unwrap();
    let vp = mgr.create_virtual_pointer(Some(&seat), &qh, ());
    let mut t = 0u32;
    let (mut ex, mut ey) = (1280u32, 720u32);
    let mut st = S;
    q.roundtrip(&mut st).unwrap();
    for step in std::env::args().skip(1) {
        let p: Vec<&str> = step.split_whitespace().collect();
        t += 10;
        match p[0] {
            "sleep" => std::thread::sleep(std::time::Duration::from_millis(p[1].parse().unwrap())),
            "move" => {
                vp.motion_absolute(t, p[1].parse().unwrap(), p[2].parse().unwrap(), ex, ey);
                vp.frame();
            }
            "press" => {
                vp.button(t, 0x110, ButtonState::Pressed);
                vp.frame();
            }
            "release" => {
                vp.button(t, 0x110, ButtonState::Released);
                vp.frame();
            }
            "rpress" => {
                vp.button(t, 0x111, ButtonState::Pressed);
                vp.frame();
            }
            "rrelease" => {
                vp.button(t, 0x111, ButtonState::Released);
                vp.frame();
            }
            "extent" => {
                ex = p[1].parse().unwrap();
                ey = p[2].parse().unwrap();
            }
            _ => {}
        }
        let _ = conn.flush();
        let _ = q.roundtrip(&mut st);
    }
}
