use crate::compression_links::LINK_TEXT_LIMIT;
use crate::compression_ui::{Import, Intake};
use crate::{AppPage, AppWindow, native_drop};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{ComponentHandle, Timer, Weak};
use std::cell::Cell;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::time::Duration;
use windows::Win32::Foundation::{DRAGDROP_E_NOTREGISTERED, HGLOBAL, HWND, POINTL};
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_NONE,
    IDropTarget, IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::core::{Ref, implement, w};

#[derive(Clone, Copy)]
enum Format {
    Files,
    Text {
        id: u16,
        wide: bool,
        first_line: bool,
    },
}

impl Format {
    fn description(self) -> FORMATETC {
        FORMATETC {
            cfFormat: match self {
                Self::Files => CF_HDROP.0,
                Self::Text { id, .. } => id,
            },
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
            ..Default::default()
        }
    }
}

#[implement(IDropTarget)]
struct DropTarget {
    ui: Weak<AppWindow>,
    receive: Import,
    link_formats: [Format; 5],
    current: Cell<Option<Format>>,
}

impl DropTarget {
    fn can_receive(&self, format: Format) -> bool {
        self.ui.upgrade().is_some_and(|ui| {
            native_drop::ready(&ui)
                && (matches!(format, Format::Files)
                    || ui.get_active_page() == AppPage::Tools && ui.get_tools_section() == 0)
        })
    }

    fn format(&self, data: &IDataObject) -> Option<Format> {
        [Format::Files]
            .into_iter()
            .chain(self.link_formats)
            .find(|format| {
                matches!(format, Format::Files | Format::Text { id: 1.., .. })
                && self.can_receive(*format)
                // Querying metadata here avoids pulling a virtual file into memory on hover.
                && unsafe { data.QueryGetData(&format.description()) }.0 == 0
            })
    }

    fn update_hover(&self, hover: bool) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_drag_hover(hover);
        }
    }
}

fn effect(value: *mut DROPEFFECT, accepts: bool) -> bool {
    // OLE owns the valid in/out pointer for the duration of this call.
    unsafe {
        if let Some(value) = value.as_mut() {
            *value = if accepts && (*value & DROPEFFECT_COPY) == DROPEFFECT_COPY {
                DROPEFFECT_COPY
            } else if accepts && (*value & DROPEFFECT_LINK) == DROPEFFECT_LINK {
                DROPEFFECT_LINK
            } else {
                DROPEFFECT_NONE
            };
            return *value != DROPEFFECT_NONE;
        }
    }
    false
}

#[allow(non_snake_case)]
impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        output: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let format = data.as_ref().and_then(|data| self.format(data));
        self.current.set(format);
        self.update_hover(effect(output, format.is_some()));
        Ok(())
    }

    fn DragOver(
        &self,
        _: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        output: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        self.update_hover(effect(
            output,
            self.current
                .get()
                .is_some_and(|format| self.can_receive(format)),
        ));
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        self.current.set(None);
        self.update_hover(false);
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        output: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        self.current.set(None);
        self.update_hover(false);
        let input = data.as_ref().and_then(|data| {
            let format = self.format(data)?;
            read_drop(data, format)
        });
        if effect(output, input.is_some())
            && let Some(input) = input
        {
            let weak = self.ui.clone();
            let receive = self.receive.clone();
            Timer::single_shot(Duration::ZERO, move || {
                if let Some(ui) = weak.upgrade() {
                    receive(&ui, input);
                }
            });
        }
        Ok(())
    }
}

struct Medium(STGMEDIUM);
impl Drop for Medium {
    fn drop(&mut self) {
        // GetData transfers the medium to the receiver; OLE releases its storage.
        unsafe { ReleaseStgMedium(&mut self.0) };
    }
}

fn read_drop(data: &IDataObject, format: Format) -> Option<Intake> {
    let medium = Medium(unsafe { data.GetData(&format.description()) }.ok()?);
    if medium.0.tymed != TYMED_HGLOBAL.0 as u32 {
        return None;
    }
    // The verified tymed selects the hGlobal member of the union.
    let global = unsafe { medium.0.u.hGlobal };
    if global.is_invalid() {
        return None;
    }
    match format {
        Format::Files => read_paths(global).map(Intake::Paths),
        Format::Text {
            wide, first_line, ..
        } => {
            let mut text = read_text(global, wide)?;
            if first_line && let Some(end) = text.find(['\r', '\n']) {
                text.truncate(end);
            }
            (!text.trim().is_empty()).then_some(Intake::Link(text))
        }
    }
}

fn read_paths(global: HGLOBAL) -> Option<Vec<PathBuf>> {
    let drop = HDROP(global.0);
    // CF_HDROP supplies a Shell-owned file list valid until the Medium is released.
    let count = unsafe { DragQueryFileW(drop, u32::MAX, None) };
    if count == 0 || count > 16_384 {
        return None;
    }
    Some(
        (0..count)
            .filter_map(|index| {
                let length = unsafe { DragQueryFileW(drop, index, None) };
                if length == 0 || length > 32_767 {
                    return None;
                }
                let mut path = vec![0; length as usize + 1];
                let written = unsafe { DragQueryFileW(drop, index, Some(&mut path)) };
                (written > 0 && written <= length).then(|| {
                    PathBuf::from(std::ffi::OsString::from_wide(&path[..written as usize]))
                })
            })
            .collect(),
    )
}

fn read_text(global: HGLOBAL, wide: bool) -> Option<String> {
    let size = unsafe { GlobalSize(global) };
    if size == 0 || size > (LINK_TEXT_LIMIT + 1) * 2 {
        return None;
    }
    let address = unsafe { GlobalLock(global) };
    if address.is_null() {
        return None;
    }
    // The allocation is locked and the size is the OS-reported readable length.
    let bytes = unsafe { std::slice::from_raw_parts(address.cast::<u8>(), size) };
    let text = if wide {
        let values = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .take_while(|value| *value != 0)
            .collect::<Vec<_>>();
        String::from_utf16_lossy(&values)
    } else {
        let end = bytes
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end]).into_owned()
    };
    let _ = unsafe { GlobalUnlock(global) };
    (text.len() <= LINK_TEXT_LIMIT).then_some(text)
}

pub(crate) fn install(
    ui: &AppWindow,
    window: &slint::winit_030::winit::window::Window,
    receive: Import,
) -> Result<(), String> {
    let handle = window.window_handle().map_err(|error| error.to_string())?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return Err("FilEx window unavailable.".into());
    };
    let hwnd = HWND(handle.hwnd.get() as _);
    let text = |id: u16, wide, first_line| Format::Text {
        id,
        wide,
        first_line,
    };
    // Winit has already initialized OLE on this window thread and registered its
    // CF_HDROP-only target. Replace it with one that also understands browser URLs.
    unsafe {
        let target: IDropTarget = DropTarget {
            ui: ui.as_weak(),
            receive,
            current: Cell::new(None),
            link_formats: [
                text(
                    RegisterClipboardFormatW(w!("UniformResourceLocatorW")) as u16,
                    true,
                    false,
                ),
                text(
                    RegisterClipboardFormatW(w!("text/x-moz-url")) as u16,
                    true,
                    true,
                ),
                text(
                    RegisterClipboardFormatW(w!("text/uri-list")) as u16,
                    false,
                    false,
                ),
                text(
                    RegisterClipboardFormatW(w!("UniformResourceLocator")) as u16,
                    false,
                    false,
                ),
                text(CF_UNICODETEXT.0, true, false),
            ],
        }
        .into();
        if let Err(error) = RevokeDragDrop(hwnd)
            && error.code() != DRAGDROP_E_NOTREGISTERED
        {
            return Err(format!("Could not replace the file drop target: {error}"));
        }
        RegisterDragDrop(hwnd, &target)
            .map_err(|error| format!("Could not enable file and link drops: {error}"))
    }
}
