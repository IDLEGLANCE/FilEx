use std::marker::PhantomData;
use std::rc::Rc;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

pub(crate) struct Apartment(PhantomData<Rc<()>>);

impl Apartment {
    pub(crate) fn initialize() -> windows::core::Result<Self> {
        // SAFETY: no reserved argument is supplied and each success is balanced by Drop.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok()?;
        Ok(Self(PhantomData))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: this guard stays on the thread that initialized COM.
        unsafe { CoUninitialize() };
    }
}
