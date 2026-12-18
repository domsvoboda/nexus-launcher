//! Picks the renderer for the launcher's windows before the first one exists.
//!
//! OpenGL keeps full-window transitions at the display's refresh rate, which
//! the software renderer cannot do on a large screen. Slint creates its GL
//! context together with the window and cannot fall back by then, so the driver
//! is tried here first.

use std::ffi::{c_char, c_int, c_void, CStr};

/// `SLINT_BACKEND` stays in charge when it is set, e.g. `winit-software`.
pub const OVERRIDE: &str = "SLINT_BACKEND";
pub const SOFTWARE: &str = "winit-software";

/// Returns whether the windows render with OpenGL by our own choice.
pub fn select() -> Result<bool, slint::PlatformError> {
    if std::env::var_os(OVERRIDE).is_some() {
        return Ok(false);
    }
    let name = match driver() {
        Some(name) if !emulated(&name) => "femtovg",
        Some(name) => {
            eprintln!("[nexus] OpenGL runs on the CPU here ({name}); using the software renderer");
            "software"
        }
        None => {
            eprintln!("[nexus] OpenGL is unavailable; using the software renderer");
            "software"
        }
    };
    slint::BackendSelector::new().backend_name("winit".into()).renderer_name(name.into()).select()?;
    Ok(name == "femtovg")
}

// Mesa's CPU rasterizers are slower than Slint's own software renderer.
fn emulated(driver: &str) -> bool {
    let driver = driver.to_ascii_lowercase();
    ["llvmpipe", "softpipe", "swrast", "software rasterizer", "swiftshader"].iter().any(|name| driver.contains(name))
}

/// The name of the GL driver behind a throwaway OpenGL ES 2 context.
fn driver() -> Option<String> {
    type Handle = *mut c_void;
    const NONE: c_int = 0x3038;
    const CONFIG: [c_int; 5] = [0x3033, 0x0001, 0x3040, 0x0004, NONE]; // SURFACE_TYPE=PBUFFER, RENDERABLE_TYPE=ES2
    const PIXEL: [c_int; 5] = [0x3057, 1, 0x3056, 1, NONE]; // WIDTH=1, HEIGHT=1
    const ES2: [c_int; 3] = [0x3098, 2, NONE]; // CONTEXT_CLIENT_VERSION=2
    const OPENGL_ES_API: u32 = 0x30A0;
    const PLATFORM_DEVICE: u32 = 0x313F;
    const GL_RENDERER: u32 = 0x1F01;
    // SAFETY: the signatures are those of EGL 1.4 and OpenGL ES 2. Every handle
    // is checked before use and released on this thread. The library stays
    // loaded because drivers do not support being unloaded.
    unsafe {
        let egl = std::mem::ManuallyDrop::new(libloading::Library::new("libEGL.so.1").ok()?);
        macro_rules! symbol {
            ($name:literal, $type:ty) => {
                *egl.get::<$type>(concat!($name, "\0").as_bytes()).ok()?
            };
        }
        let get_display = symbol!("eglGetDisplay", unsafe extern "C" fn(Handle) -> Handle);
        let initialize = symbol!("eglInitialize", unsafe extern "C" fn(Handle, *mut c_int, *mut c_int) -> u32);
        let terminate = symbol!("eglTerminate", unsafe extern "C" fn(Handle) -> u32);
        let bind_api = symbol!("eglBindAPI", unsafe extern "C" fn(u32) -> u32);
        let choose_config = symbol!("eglChooseConfig", unsafe extern "C" fn(Handle, *const c_int, *mut Handle, c_int, *mut c_int) -> u32);
        let create_surface = symbol!("eglCreatePbufferSurface", unsafe extern "C" fn(Handle, Handle, *const c_int) -> Handle);
        let create_context = symbol!("eglCreateContext", unsafe extern "C" fn(Handle, Handle, Handle, *const c_int) -> Handle);
        let make_current = symbol!("eglMakeCurrent", unsafe extern "C" fn(Handle, Handle, Handle, Handle) -> u32);
        let get_proc = symbol!("eglGetProcAddress", unsafe extern "C" fn(*const c_char) -> Handle);
        let none = std::ptr::null_mut();

        let render = |display: Handle| {
            let (mut config, mut found) = (none, 0);
            if bind_api(OPENGL_ES_API) == 0
                || choose_config(display, CONFIG.as_ptr(), &mut config, 1, &mut found) == 0
                || found == 0
            {
                return None;
            }
            let surface = create_surface(display, config, PIXEL.as_ptr());
            let context = create_context(display, config, none, ES2.as_ptr());
            if surface.is_null() || context.is_null() || make_current(display, surface, surface, context) == 0 {
                return None;
            }
            let get_string = get_proc(c"glGetString".as_ptr());
            let name = (!get_string.is_null()).then(|| {
                let get_string: unsafe extern "C" fn(u32) -> *const c_char = std::mem::transmute(get_string);
                get_string(GL_RENDERER)
            });
            let name = name.filter(|name| !name.is_null()).map(|name| CStr::from_ptr(name).to_string_lossy().into_owned());
            make_current(display, none, none, none);
            name
        };
        let probe = |display: Handle| {
            if display.is_null() || initialize(display, none.cast(), none.cast()) == 0 {
                return None;
            }
            let name = render(display);
            // Also releases the context and surface.
            terminate(display);
            name
        };
        // Some drivers have no default display under X11 although their
        // windows work, so ask the GPUs themselves next.
        probe(get_display(none)).or_else(|| {
            let (query, platform) = (get_proc(c"eglQueryDevicesEXT".as_ptr()), get_proc(c"eglGetPlatformDisplayEXT".as_ptr()));
            if query.is_null() || platform.is_null() {
                return None;
            }
            let query: unsafe extern "C" fn(c_int, *mut Handle, *mut c_int) -> u32 = std::mem::transmute(query);
            let platform: unsafe extern "C" fn(u32, Handle, *const c_int) -> Handle = std::mem::transmute(platform);
            let (mut devices, mut found) = ([none; 8], 0);
            if query(devices.len() as c_int, devices.as_mut_ptr(), &mut found) == 0 {
                return None;
            }
            devices.iter().take(found.max(0) as usize).find_map(|device| probe(platform(PLATFORM_DEVICE, *device, std::ptr::null())))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_rasterizers_are_not_taken_for_a_gpu() {
        for name in ["llvmpipe (LLVM 19.1.0, 256 bits)", "softpipe", "Google SwiftShader"] {
            assert!(emulated(name), "{name}");
        }
        for name in ["NVIDIA GeForce RTX 5080/PCIe/SSE2", "AMD Radeon Graphics (radeonsi, vangogh)", "Mesa Intel(R) UHD Graphics 620"] {
            assert!(!emulated(name), "{name}");
        }
    }

    #[test]
    #[ignore = "depends on the GPU driver of this machine"]
    fn reports_this_machines_driver() {
        let began = std::time::Instant::now();
        eprintln!("[renderer] {:?} in {:?}", driver(), began.elapsed());
    }
}
