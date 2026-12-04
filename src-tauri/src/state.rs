// SPDX-License-Identifier: MPL-2.0

//! Tauri host adapter. The native core owns the scheduler.
use anyhow::Result;
use tauri::{AppHandle, Emitter, Listener, Manager};
pub(crate) use tyut_keepalive_core::state::{ConnectionState, Event, Scheduler, SharedStatus, Status};
use tyut_keepalive_core::{state::Observer, telemetry::Kind};

struct GuiObserver(AppHandle);
impl Observer for GuiObserver {
    fn status(&self, status: &Status) {
        let _ = self.0.emit("status", status.clone());
    }
    fn state(&self, status: &Status, observation: Option<bool>, authenticated: bool) {
        crate::telemetry::on_state(&self.0, status.state, observation, authenticated);
        crate::tray::update(&self.0, status);
    }
    fn context_changed(&self, kind: Kind) {
        crate::telemetry::context_changed(&self.0, kind);
    }
    fn credentials_changed(&self) {
        crate::telemetry::credentials_changed(&self.0);
    }
}

pub(crate) fn start_worker(app: AppHandle, shared: SharedStatus) -> Result<()> {
    let dir = app.path().app_data_dir()?;
    let (scheduler, _worker) = tyut_keepalive_core::state::start_worker(
        dir, shared, GuiObserver(app.clone()),
    )?;
    app.manage(scheduler.clone());
    let suspend = scheduler.clone();
    app.listen("power-monitor://suspend", move |_| { let _ = suspend.send(Event::Suspend); });
    app.listen("power-monitor://resume", move |_| { let _ = scheduler.send(Event::Wake); });
    Ok(())
}
