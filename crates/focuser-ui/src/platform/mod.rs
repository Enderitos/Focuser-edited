pub(crate) mod instance;
pub(crate) mod lifecycle;
pub(crate) mod maintenance;
#[cfg(not(feature = "native-slint"))]
mod override_answer;
mod resident;
mod schedule_slots;
#[cfg(feature = "native-slint")]
mod settings_files;
#[cfg(feature = "native-slint")]
mod slint_backend;
#[cfg(feature = "native-slint")]
mod slint_commands;
pub(crate) mod slint_launch;
#[cfg(feature = "native-slint")]
pub(crate) mod slint_process;
#[cfg(feature = "native-slint")]
mod slint_startup;
#[cfg(feature = "native-slint")]
mod slint_websites;
pub(crate) mod startup_recovery;
pub mod tray;
#[cfg(not(feature = "native-slint"))]
mod website_override;
#[cfg(not(feature = "native-slint"))]
mod website_settings;
