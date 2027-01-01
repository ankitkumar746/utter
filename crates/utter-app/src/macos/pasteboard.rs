//! The general pasteboard (clipboard): snapshot, write, restore. Data is copied out as
//! bytes, never logged.

use std::sync::mpsc;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSPasteboard, NSPasteboardContentsOptions, NSPasteboardItem, NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSData, NSString};

use crate::output::{CONCEALED_TYPE, Item, Pasteboard, Snapshot};

/// NSPasteboardTypeString's value (reading the constant is unsafe).
const TYPE_STRING: &str = "public.utf8-plain-text";
/// nspasteboard.org's marker: clipboard managers skip this content.
const TYPE_TRANSIENT: &str = "org.nspasteboard.TransientType";
/// The longest a snapshot may take (an app that promised lazy data may be slow).
const SNAPSHOT_TIME: Duration = Duration::from_millis(500);

/// The general pasteboard.
#[derive(Debug, Default)]
pub struct General;

fn change_count() -> i64 {
    NSPasteboard::generalPasteboard().changeCount() as i64
}

fn read_items(cap: usize) -> Snapshot {
    let pb = NSPasteboard::generalPasteboard();
    let mut items = Vec::new();
    let (mut bytes, mut skipped) = (0usize, 0usize);
    let items_now = pb.pasteboardItems();
    let all = || items_now.iter().flat_map(|a| a.iter());
    // A password manager's concealed content is not read at all (types only).
    if all().any(|item| item.types().iter().any(|t| t.to_string() == CONCEALED_TYPE)) {
        return Snapshot::Concealed;
    }
    for item in all() {
        let mut saved = Vec::new();
        for ty in item.types().iter() {
            match item.dataForType(&ty) {
                Some(data) => {
                    bytes += data.len();
                    if bytes > cap {
                        return Snapshot::TooBig;
                    }
                    saved.push((ty.to_string(), data.to_vec()));
                }
                None => skipped += 1,
            }
        }
        items.push(Item(saved));
    }
    Snapshot::Items { items, skipped }
}

fn writing(item: Retained<NSPasteboardItem>) -> Retained<ProtocolObject<dyn NSPasteboardWriting>> {
    ProtocolObject::from_retained(item)
}

/// Whether words that utter is typing just now are on the clipboard. Looks at the types only.
pub fn typing_now() -> bool {
    let types = NSPasteboard::generalPasteboard().types();
    types.is_some_and(|types| types.iter().any(|t| t.to_string() == TYPE_TRANSIENT))
}

impl Pasteboard for General {
    fn clear(&mut self) {
        NSPasteboard::generalPasteboard().clearContents();
    }

    fn change_count(&self) -> i64 {
        change_count()
    }

    fn snapshot(&self, cap: usize) -> Snapshot {
        // On its own thread with a time limit: reading promised data runs other apps' code.
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("utter-clipboard".into())
            .spawn(move || {
                let _ = tx.send(read_items(cap));
            });
        if spawned.is_err() {
            return Snapshot::Unreadable;
        }
        rx.recv_timeout(SNAPSHOT_TIME)
            .unwrap_or(Snapshot::Unreadable)
    }

    fn write_text(&mut self, text: &str, transient: bool) -> i64 {
        let pb = NSPasteboard::generalPasteboard();
        // Clear, and keep it off other devices (Universal Clipboard): what the user said stays
        // on this Mac, also when it is only copied (user, 2026-12-25).
        pb.prepareForNewContentsWithOptions(NSPasteboardContentsOptions::CurrentHostOnly);
        let item = NSPasteboardItem::new();
        item.setString_forType(&NSString::from_str(text), &NSString::from_str(TYPE_STRING));
        if transient {
            item.setData_forType(&NSData::new(), &NSString::from_str(TYPE_TRANSIENT));
        }
        pb.writeObjects(&NSArray::from_retained_slice(&[writing(item)]));
        change_count()
    }

    fn restore(&mut self, items: &[Item]) {
        let pb = NSPasteboard::generalPasteboard();
        let objects: Vec<_> = items
            .iter()
            .filter(|i| !i.0.is_empty())
            .map(|i| {
                let item = NSPasteboardItem::new();
                for (ty, data) in &i.0 {
                    item.setData_forType(&NSData::with_bytes(data), &NSString::from_str(ty));
                }
                // Already in clipboard managers' history if they wanted it: written
                // again while another app is in front, it must not be recorded twice.
                item.setData_forType(&NSData::new(), &NSString::from_str(TYPE_TRANSIENT));
                writing(item)
            })
            .collect();
        // This Mac only: what is put back never goes to other devices.
        pb.prepareForNewContentsWithOptions(NSPasteboardContentsOptions::CurrentHostOnly);
        if !objects.is_empty() {
            pb.writeObjects(&NSArray::from_retained_slice(&objects));
        }
    }
}
