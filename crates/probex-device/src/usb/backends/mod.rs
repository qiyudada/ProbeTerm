//! Platform backends: one module per platform that can enumerate the bus.
//!
//! Each builds a [`UsbTree`](crate::usb::model::UsbTree). They differ in how much
//! they can see and say so through `detail_level`, rather than filling the gaps with
//! plausible-looking values. Both compile everywhere; only the Windows native
//! enumeration is `cfg(windows)`.

pub mod linux_sysfs;
pub mod windows_pnp;
