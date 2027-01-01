//! Camera2 NDK lifecycle controller and state machine.

use asap_core::error::{AsapError, Result};

/// Active camera lens facing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CameraFacing {
    #[default]
    Back,
    Front,
}

/// Lifecycle state of the native camera pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CameraState {
    #[default]
    Idle,
    AwaitingPermission,
    PermissionDenied,
    Previewing,
    Capturing,
    Paused,
    Unavailable,
}

/// Lifecycle-aware controller managing Camera2 NDK state without coupling to UI theme changes.
#[derive(Debug, Default)]
pub struct CameraController {
    state: CameraState,
    facing: CameraFacing,
    flash_on: bool,
}

impl CameraController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self) -> CameraState {
        self.state
    }

    pub fn facing(&self) -> CameraFacing {
        self.facing
    }

    pub fn flash_on(&self) -> bool {
        self.flash_on
    }

    pub fn on_permission_granted(&mut self) {
        self.state = CameraState::Previewing;
    }

    pub fn on_permission_denied(&mut self) {
        self.state = CameraState::PermissionDenied;
    }

    pub fn on_pause(&mut self) {
        if self.state == CameraState::Previewing || self.state == CameraState::Capturing {
            self.state = CameraState::Paused;
        }
    }

    pub fn on_resume(&mut self) {
        if self.state == CameraState::Paused {
            self.state = CameraState::Previewing;
        }
    }

    pub fn toggle_flash(&mut self) -> bool {
        self.flash_on = !self.flash_on;
        self.flash_on
    }

    pub fn switch_camera(&mut self) -> CameraFacing {
        self.facing = match self.facing {
            CameraFacing::Back => CameraFacing::Front,
            CameraFacing::Front => CameraFacing::Back,
        };
        if self.facing == CameraFacing::Front {
            self.flash_on = false;
        }
        self.facing
    }

    pub fn begin_capture(&mut self) -> Result<()> {
        match self.state {
            CameraState::PermissionDenied => Err(AsapError::PermissionDenied),
            CameraState::Unavailable => Err(AsapError::Camera("Camera unavailable".to_string())),
            _ => {
                self.state = CameraState::Capturing;
                Ok(())
            }
        }
    }

    pub fn end_capture(&mut self) {
        if self.state == CameraState::Capturing {
            self.state = CameraState::Previewing;
        }
    }

    pub fn status_label(&self) -> &'static str {
        match self.state {
            CameraState::Idle => "Camera ready",
            CameraState::AwaitingPermission => "Requesting camera permission...",
            CameraState::PermissionDenied => "Camera permission denied — tap Gallery to import",
            CameraState::Previewing => "Live preview active",
            CameraState::Capturing => "Capturing high-res frame...",
            CameraState::Paused => "Camera paused",
            CameraState::Unavailable => "Camera unavailable",
        }
    }
}
