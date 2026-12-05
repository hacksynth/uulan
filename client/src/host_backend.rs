//! The Windows host behind the shared UI's "允许被控" switch.

use crate::host::{self, HostOptions, Server};
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct WinHost {
    /// Started on first use and kept (sockets stay bound); switching off only gates it.
    server: Mutex<Option<Arc<Server>>>,
}

impl uulan_ui::HostBackend for WinHost {
    fn start(&self, port: u16, password: &str, on_status: Box<dyn Fn(Option<String>) + Send + Sync>) -> anyhow::Result<()> {
        let mut g = self.server.lock().unwrap();
        let server = match g.as_ref() {
            Some(s) => s.clone(),
            None => {
                let s = host::start(HostOptions { port, password: password.to_string(), ..Default::default() })?;
                *g = Some(s.clone());
                s
            }
        };
        server.set_password(password);
        server.set_on_status(on_status);
        server.set_enabled(true);
        Ok(())
    }

    fn stop(&self) {
        if let Some(s) = self.server.lock().unwrap().as_ref() {
            s.set_enabled(false);
        }
    }

    fn disconnect(&self) {
        if let Some(s) = self.server.lock().unwrap().as_ref() {
            s.disconnect();
        }
    }

    fn set_password(&self, password: &str) {
        if let Some(s) = self.server.lock().unwrap().as_ref() {
            s.set_password(password);
        }
    }
}
