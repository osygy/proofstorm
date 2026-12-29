//! Small things the views ask of the browser.
use leptos::{prelude::*, task::spawn_local};
use std::{cell::Cell, future::poll_fn, pin::pin, rc::Rc, task::Poll};

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok()?
}
pub fn saved(key: &str) -> Option<String> {
    storage()?.get_item(key).ok()?
}
/// `None` if the browser refuses.
pub fn save(key: &str, value: &str) -> Option<()> {
    storage()?.set_item(key, value).ok()
}

/// Whether the window has room for more than one column, if it says how wide
/// it is.
pub fn is_wide() -> Option<bool> {
    let width = web_sys::window()?.inner_width().ok()?.as_f64()?;
    Some(width > 760.0)
}

/// Run `read` whenever something `track` reads changes and it returns true.
/// Reads never overlap: a change during one causes one more after it. Leaving
/// the calling view drops a read halfway, with everything it would have set.
pub fn reread<F: Future<Output = ()> + 'static>(
    track: impl Fn() -> bool + 'static,
    read: impl Fn() -> F + 'static,
) {
    let view = StoredValue::new(());
    let read = Rc::new(read);
    let busy = Rc::new(Cell::new(false));
    let dirty = Rc::new(Cell::new(false));
    Effect::new(move |_| {
        if !track() {
            return;
        }
        dirty.set(true);
        if busy.replace(true) {
            return;
        }
        let (read, busy, dirty) = (read.clone(), busy.clone(), dirty.clone());
        spawn_local(async move {
            while dirty.replace(false) {
                let mut read = pin!(read());
                poll_fn(|context| {
                    if view.is_disposed() {
                        return Poll::Ready(());
                    }
                    read.as_mut().poll(context)
                })
                .await;
            }
            busy.set(false);
        });
    });
}
