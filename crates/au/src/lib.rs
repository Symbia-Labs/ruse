//! Exports a RUSE plugin as an Audio Unit (version 2, an effect or an instrument). macOS only.
//!
//! The plugin's crate stays free of unsafe code. A small companion crate calls [`export_au!`], which
//! defines the factory function the component's `Info.plist` names. The `package_plugin` tool in
//! `ruse-mcp` writes that crate, builds it and assembles the `.component` bundle.
//!
//! ```ignore
//! ruse_au::export_au! {
//!     plugin: my_plugin::MyPlugin,
//!     factory: MyPluginFactory,
//! }
//! ```
#![cfg(target_os = "macos")]

pub mod check;
pub mod chooser;
pub mod host;
mod host_ui;
pub mod main_thread;
mod objc;
pub mod sys;
pub mod wrapper;

/// Defines the factory function for a plugin type that implements `ruse_core::Plugin` and `Default`.
/// The function's name goes in the component's `factoryFunction` entry.
#[macro_export]
macro_rules! export_au {
    (plugin: $plugin:ty, factory: $factory:ident $(,)?) => {
        #[no_mangle]
        pub unsafe extern "C" fn $factory(
            desc: *const $crate::sys::AudioComponentDescription,
        ) -> *mut $crate::sys::PlugInInterface {
            $crate::wrapper::create_named::<$plugin>(desc, env!("CARGO_PKG_NAME"))
        }
    };
    // For a plugin that runs another effect: a window where a person chooses it.
    (plugin: $plugin:ty, factory: $factory:ident, window: chooser $(,)?) => {
        $crate::chooser_class!(concat!("RuseChooser_", env!("CARGO_CRATE_NAME"), "\0"));

        #[no_mangle]
        pub unsafe extern "C" fn $factory(
            desc: *const $crate::sys::AudioComponentDescription,
        ) -> *mut $crate::sys::PlugInInterface {
            $crate::wrapper::create_with_window::<$plugin>(desc, env!("CARGO_PKG_NAME"), Some(&RUSE_CHOOSER_CLASS))
        }
    };
}
