// SPDX-License-Identifier: MPL-2.0
//! Host adapter over the vendored MIT/Apache-2.0 native backend.
use crate::{events::NativeEvent, platform};
use tyut_keepalive_core::state::{Event, Scheduler};

pub(crate) struct Monitor {
    backend: Box<dyn platform::PowerBackend>,
    dispatcher: Option<std::thread::JoinHandle<()>>,
}
impl Monitor {
    pub(crate) fn start(scheduler: Scheduler) -> Option<Self> {
        let backend = platform::backend();
        let (tx, rx) = std::sync::mpsc::channel();
        if backend.start(tx).is_err() {
            backend.stop();
            tyut_keepalive_core::log("系统电源事件监听不可用，保留网络监听和定时检测");
            return None;
        }
        let dispatcher = std::thread::spawn(move || {
            while let Ok(event) = rx.recv() {
                let event = match event {
                    NativeEvent::Suspend => Event::Suspend,
                    NativeEvent::Resume => Event::Wake,
                    NativeEvent::Requery => continue,
                };
                if scheduler.send(event).is_err() { break; }
            }
        });
        Some(Self { backend, dispatcher: Some(dispatcher) })
    }
}
impl Drop for Monitor {
    fn drop(&mut self) {
        self.backend.stop();
        if let Some(thread) = self.dispatcher.take() { let _ = thread.join(); }
    }
}
