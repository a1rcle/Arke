//! A folder's properties in one request (#1009).
//!
//! Asked one object at a time, a phone answers in some tens of milliseconds each: a camera folder
//! of 1,400 photos took a minute. WPD's bulk interface has the phone send the properties of
//! everything in a folder at once. Not every device can; those are asked one by one as before.

#![expect(
    clippy::inline_always,
    clippy::ref_as_ptr,
    reason = "in the code #[implement] generates"
)]

use std::collections::HashMap;
use std::time::Duration;

use arke_core::wide;
use windows::Win32::Devices::PortableDevices::{
    IPortableDeviceKeyCollection, IPortableDeviceProperties, IPortableDevicePropertiesBulk,
    IPortableDevicePropertiesBulkCallback, IPortableDevicePropertiesBulkCallback_Impl,
    IPortableDeviceValuesCollection, WPD_OBJECT_CONTENT_TYPE, WPD_OBJECT_FORMAT_ALL, WPD_OBJECT_ID,
};
use windows::core::{GUID, HRESULT, Interface as _, PCWSTR, Ref, implement};

use super::{Child, child_from, text_value};

/// Folders with fewer objects than this are asked one by one: as fast, and it works everywhere.
pub(super) const WORTH_IT: usize = 16;
/// How long the device may stay silent before it counts as not able to do this.
pub(super) const SILENCE: Duration = Duration::from_secs(20);

/// What the device sent, as read on the thread it was sent on.
enum Sent {
    /// Some of the objects.
    Objects(Vec<Child>),
    /// That was all of it, or it failed.
    End(HRESULT),
}

#[implement(IPortableDevicePropertiesBulkCallback)]
struct Receiver {
    tx: flume::Sender<Sent>,
}

impl IPortableDevicePropertiesBulkCallback_Impl for Receiver_Impl {
    fn OnStart(&self, _context: *const GUID) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnProgress(
        &self,
        _context: *const GUID,
        results: Ref<'_, IPortableDeviceValuesCollection>,
    ) -> windows::core::Result<()> {
        // Ignored here and below: nobody is waiting anymore.
        let _ = self.tx.send(Sent::Objects(read(results.ok()?)?));
        Ok(())
    }

    fn OnEnd(&self, _context: *const GUID, status: HRESULT) -> windows::core::Result<()> {
        let _ = self.tx.send(Sent::End(status));
        Ok(())
    }
}

/// The objects in one part of the answer. One whose id, kind or name didn't come along is left
/// out, to be asked for by itself.
fn read(results: &IPortableDeviceValuesCollection) -> windows::core::Result<Vec<Child>> {
    let mut count = 0u32;
    // SAFETY: a COM call on the thread that got the results; the out pointer is valid.
    unsafe { results.GetCount(&raw mut count) }?;
    let mut objects = Vec::with_capacity(count as usize);
    for at in 0..count {
        // SAFETY: a COM call on the thread that got the results; `at` is below the count.
        let values = unsafe { results.GetAt(at) }?;
        // SAFETY: a COM call on the thread that got the results.
        if unsafe { values.GetGuidValue(&WPD_OBJECT_CONTENT_TYPE) }.is_err() {
            continue;
        }
        objects.extend(text_value(&values, &WPD_OBJECT_ID).and_then(|id| child_from(&id, &values)));
    }
    Ok(objects)
}

/// The objects right inside `parent` by id, as many as the device sent (`parent` itself may be
/// among them); `None` when it can't do this.
pub(super) fn children(
    properties: &IPortableDeviceProperties,
    keys: &IPortableDeviceKeyCollection,
    parent: &str,
) -> Option<HashMap<String, Child>> {
    let bulk: IPortableDevicePropertiesBulk = properties.cast().ok()?;
    let (tx, rx) = flume::unbounded();
    let receiver: IPortableDevicePropertiesBulkCallback = Receiver { tx }.into();
    let parent = wide(parent);
    // SAFETY: a COM call on the WPD thread; the format is static, parent is NUL-terminated and
    // outlives the call.
    let context = unsafe {
        bulk.QueueGetValuesByObjectFormat(
            &WPD_OBJECT_FORMAT_ALL,
            PCWSTR(parent.as_ptr()),
            1,
            keys,
            &receiver,
        )
    }
    .inspect_err(|e| log::info!("portable device: no bulk properties: {e}"))
    .ok()?;
    // SAFETY: a COM call on the WPD thread; the context outlives it.
    unsafe { bulk.Start(&raw const context) }
        .inspect_err(|e| log::info!("portable device: bulk properties didn't start: {e}"))
        .ok()?;
    let mut found = HashMap::new();
    loop {
        match rx.recv_timeout(SILENCE) {
            Ok(Sent::Objects(objects)) => {
                found.extend(objects.into_iter().map(|o| (o.id.clone(), o)));
            }
            Ok(Sent::End(status)) => {
                if status.is_err() {
                    log::info!("portable device: bulk properties ended with {status:?}");
                }
                break;
            }
            Err(e) => {
                log::warn!("portable device: bulk properties: {e}");
                // Ignored: it is given up on either way.
                // SAFETY: a COM call on the WPD thread; the context outlives it.
                let _ = unsafe { bulk.Cancel(&raw const context) };
                return None;
            }
        }
    }
    (!found.is_empty()).then_some(found)
}
