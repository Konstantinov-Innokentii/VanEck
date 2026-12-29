//! The hinge angle sensor of MacBooks.

use std::ptr::NonNull;

use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString};
use objc2_io_kit::{IOHIDDevice, IOHIDManager, IOHIDReportType};

pub struct LidSensor {
    device: CFRetained<IOHIDDevice>,
    // Closing the manager would close the device.
    _manager: CFRetained<IOHIDManager>,
}

// SAFETY: IOHIDDevice may be used from any thread, one at a time, and the
// sensor is neither `Clone` nor `Sync`.
unsafe impl Send for LidSensor {}

impl LidSensor {
    const APPLE: i32 = 0x05ac;
    const SENSOR_PAGE: i32 = 0x20;
    const HINGE_ANGLE: i32 = 0x8a;

    /// Returns none on a Mac without the sensor.
    pub fn open() -> Option<Self> {
        let matching = CFDictionary::from_slices(
            &["VendorID", "PrimaryUsagePage", "PrimaryUsage"]
                .map(CFString::from_static_str)
                .each_ref()
                .map(|k| &**k),
            &[Self::APPLE, Self::SENSOR_PAGE, Self::HINGE_ANGLE]
                .map(CFNumber::new_i32)
                .each_ref()
                .map(|v| &**v),
        );
        let manager = IOHIDManager::new(None, 0);
        // SAFETY: the dictionary holds the string keys and numbers HID expects.
        unsafe { manager.set_device_matching(Some(matching.as_opaque())) };
        let devices = manager.devices()?;
        let mut found = vec![std::ptr::null(); devices.count() as usize];
        // SAFETY: the vector has room for every member of the set.
        unsafe { devices.values(found.as_mut_ptr()) };
        found.into_iter().find_map(|device| {
            // SAFETY: the set holds IOHIDDevices; retaining keeps this one alive.
            let device = unsafe { CFRetained::retain(NonNull::new(device.cast_mut())?.cast()) };
            let sensor = Self {
                device,
                _manager: manager.clone(),
            };
            (sensor.device.open(0) == 0 && sensor.degrees().is_some()).then_some(sensor)
        })
    }

    /// Angle between the keyboard and the display: 0 when closed.
    pub fn degrees(&self) -> Option<f64> {
        // Report 7 has hundredths of a degree; older sensors only have whole
        // degrees in report 1.
        let whole = self
            .report(1)
            .map(|b| f64::from(u16::from_le_bytes([b[1], b[2]])));
        let fine = self
            .report(7)
            .map(|b| f64::from(u32::from_le_bytes([b[1], b[2], b[3], b[4]])) / 100.0);
        match (whole, fine) {
            (Some(whole), Some(fine)) if (whole - fine).abs() < 2.0 => Some(fine),
            (whole, _) => whole,
        }
        .filter(|degrees| (0.0..=360.0).contains(degrees))
    }

    fn report(&self, id: u8) -> Option<[u8; 8]> {
        let mut bytes = [0u8; 8];
        let mut length = bytes.len() as isize;
        // SAFETY: the pointers are valid for the length given.
        let status = unsafe {
            self.device.report(
                IOHIDReportType::Feature,
                id.into(),
                NonNull::from(&mut bytes).cast(),
                NonNull::from(&mut length),
            )
        };
        (status == 0 && length >= 3 && bytes[0] == id).then_some(bytes)
    }
}
