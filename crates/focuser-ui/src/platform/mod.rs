mod instance;
#[cfg(feature = "native-slint")]
mod settings_files;
#[cfg(feature = "native-slint")]
mod slint_commands;
#[cfg(feature = "native-slint")]
mod slint_websites;
#[cfg(feature = "native-slint")]
mod startup_recovery;
pub mod tray;
#[cfg(not(feature = "native-slint"))]
mod website_override;
mod website_settings;
