//! Build-time HLSL -> DXBC shader compiler for `vitro-gfx`.
//!
//! Dynamically loads Windows' built-in `d3dcompiler_47.dll` ONLY inside `build.rs`
//! (zero SDK `fxc.exe` dependency, zero `d3dcompiler.lib` link requirement, and
//! ZERO runtime dependency on `d3dcompiler_47.dll` in the final `vitro.exe`).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

struct ShaderTarget {
    file: &'static str,
    entry: &'static str,
    profile: &'static str,
    output: &'static str,
}

const SHADER_TARGETS: &[ShaderTarget] = &[
    // Phase 0: Core image quad
    ShaderTarget {
        file: "image_quad.hlsl",
        entry: "VSMain",
        profile: "vs_5_0",
        output: "image_quad_vs.dxbc",
    },
    ShaderTarget {
        file: "image_quad.hlsl",
        entry: "PSMain",
        profile: "ps_5_0",
        output: "image_quad_ps.dxbc",
    },
    // Phase 2: Lazy Option 2 Inspector pixel shader
    ShaderTarget {
        file: "image_quad.hlsl",
        entry: "PSMainInspector",
        profile: "ps_5_0",
        output: "image_quad_inspector_ps.dxbc",
    },
    // Phase 1: Dual-Kawase Frosted Glass HUD
    ShaderTarget {
        file: "glass_kawase.hlsl",
        entry: "VSMain",
        profile: "vs_5_0",
        output: "glass_kawase_vs.dxbc",
    },
    ShaderTarget {
        file: "glass_kawase.hlsl",
        entry: "VSPanel",
        profile: "vs_5_0",
        output: "glass_panel_vs.dxbc",
    },
    ShaderTarget {
        file: "glass_kawase.hlsl",
        entry: "PSDownsample",
        profile: "ps_5_0",
        output: "glass_downsample_ps.dxbc",
    },
    ShaderTarget {
        file: "glass_kawase.hlsl",
        entry: "PSUpsample",
        profile: "ps_5_0",
        output: "glass_upsample_ps.dxbc",
    },
    ShaderTarget {
        file: "glass_kawase.hlsl",
        entry: "PSGlassComposite",
        profile: "ps_5_0",
        output: "glass_composite_ps.dxbc",
    },
    // Phase 2: Lazy Option 2 GPU Compute Histogram
    ShaderTarget {
        file: "histogram_cs.hlsl",
        entry: "CSClearHistogram",
        profile: "cs_5_0",
        output: "histogram_clear_cs.dxbc",
    },
    ShaderTarget {
        file: "histogram_cs.hlsl",
        entry: "CSHistogram",
        profile: "cs_5_0",
        output: "histogram_cs.dxbc",
    },
];

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let shader_dir = manifest_dir.join("..").join("..").join("shaders");

    println!("cargo:rerun-if-changed=build.rs");
    for file in &["image_quad.hlsl", "glass_kawase.hlsl", "histogram_cs.hlsl"] {
        let p = shader_dir.join(file);
        println!("cargo:rerun-if-changed={}", p.display());
    }

    #[cfg(windows)]
    {
        compile_all_windows(&shader_dir, &out_dir);
    }

    #[cfg(not(windows))]
    {
        // Placeholder empty bytecode for non-Windows doc/check builds.
        for t in SHADER_TARGETS {
            fs::write(out_dir.join(t.output), []).expect("write placeholder dxbc");
        }
    }
}

#[cfg(windows)]
fn compile_all_windows(shader_dir: &Path, out_dir: &Path) {
    use std::ffi::{c_char, c_void, CString};
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    const D3DCOMPILE_ENABLE_STRICTNESS: u32 = 1 << 11;
    const D3DCOMPILE_OPTIMIZATION_LEVEL3: u32 = 1 << 15;
    const D3DCOMPILE_WARNINGS_ARE_ERRORS: u32 = 1 << 18;
    const D3D_COMPILE_STANDARD_FILE_INCLUDE: *const c_void = std::ptr::without_provenance(1);

    #[repr(C)]
    struct ID3DBlobVtbl {
        query_interface: *const c_void,
        add_ref: *const c_void,
        release: unsafe extern "system" fn(*mut ID3DBlob) -> u32,
        get_buffer_pointer: unsafe extern "system" fn(*mut ID3DBlob) -> *const u8,
        get_buffer_size: unsafe extern "system" fn(*mut ID3DBlob) -> usize,
    }

    #[repr(C)]
    struct ID3DBlob {
        vtbl: *const ID3DBlobVtbl,
    }

    impl ID3DBlob {
        unsafe fn as_bytes<'a>(ptr: *mut Self) -> &'a [u8] {
            if ptr.is_null() {
                return &[];
            }
            let vtbl = &*(*ptr).vtbl;
            let data = (vtbl.get_buffer_pointer)(ptr);
            let len = (vtbl.get_buffer_size)(ptr);
            if data.is_null() || len == 0 {
                &[]
            } else {
                std::slice::from_raw_parts(data, len)
            }
        }

        unsafe fn release(ptr: *mut Self) {
            if !ptr.is_null() {
                let vtbl = &*(*ptr).vtbl;
                (vtbl.release)(ptr);
            }
        }
    }

    type D3DCompileFromFileFn = unsafe extern "system" fn(
        p_file_name: *const u16,
        p_defines: *const c_void,
        p_include: *const c_void,
        p_entrypoint: *const c_char,
        p_target: *const c_char,
        flags1: u32,
        flags2: u32,
        pp_code: *mut *mut ID3DBlob,
        pp_error_msgs: *mut *mut ID3DBlob,
    ) -> i32;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const c_char) -> *const c_void;
        fn FreeLibrary(h_lib_module: *mut c_void) -> i32;
    }

    let dll_name: Vec<u16> = "d3dcompiler_47.dll\0".encode_utf16().collect();
    let module = unsafe { LoadLibraryW(dll_name.as_ptr()) };
    if module.is_null() {
        panic!("Failed to load Windows system d3dcompiler_47.dll for build-time HLSL compilation");
    }

    let proc_name = CString::new("D3DCompileFromFile").unwrap();
    let proc_ptr = unsafe { GetProcAddress(module, proc_name.as_ptr()) };
    if proc_ptr.is_null() {
        unsafe { FreeLibrary(module) };
        panic!("Failed to resolve D3DCompileFromFile from d3dcompiler_47.dll");
    }
    let compile_fn: D3DCompileFromFileFn = unsafe { std::mem::transmute(proc_ptr) };

    let flags = D3DCOMPILE_ENABLE_STRICTNESS
        | D3DCOMPILE_OPTIMIZATION_LEVEL3
        | D3DCOMPILE_WARNINGS_ARE_ERRORS;

    for target in SHADER_TARGETS {
        let src_path = shader_dir.join(target.file);
        if !src_path.exists() {
            unsafe { FreeLibrary(module) };
            panic!("Missing HLSL shader source: {}", src_path.display());
        }

        let wide_path: Vec<u16> = src_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let c_entry = CString::new(target.entry).unwrap();
        let c_profile = CString::new(target.profile).unwrap();

        let mut code_blob: *mut ID3DBlob = ptr::null_mut();
        let mut err_blob: *mut ID3DBlob = ptr::null_mut();

        let hr = unsafe {
            compile_fn(
                wide_path.as_ptr(),
                ptr::null(),
                D3D_COMPILE_STANDARD_FILE_INCLUDE,
                c_entry.as_ptr(),
                c_profile.as_ptr(),
                flags,
                0,
                &mut code_blob,
                &mut err_blob,
            )
        };

        let err_msg = unsafe {
            let bytes = ID3DBlob::as_bytes(err_blob);
            String::from_utf8_lossy(bytes)
                .trim_end_matches('\0')
                .to_owned()
        };

        if hr < 0 || code_blob.is_null() {
            unsafe {
                ID3DBlob::release(code_blob);
                ID3DBlob::release(err_blob);
                FreeLibrary(module);
            }
            panic!(
                "HLSL compile failed for {}::{} ({}) [HRESULT=0x{:08X}]:\n{}",
                target.file, target.entry, target.profile, hr as u32, err_msg
            );
        }

        if !err_msg.is_empty() {
            unsafe {
                ID3DBlob::release(code_blob);
                ID3DBlob::release(err_blob);
                FreeLibrary(module);
            }
            panic!(
                "HLSL compiler emitted warnings for {}::{} ({}):\n{}",
                target.file, target.entry, target.profile, err_msg
            );
        }

        let bytecode = unsafe { ID3DBlob::as_bytes(code_blob) };
        let dst_path = out_dir.join(target.output);
        fs::write(&dst_path, bytecode).unwrap_or_else(|e| {
            panic!("Failed writing compiled DXBC {}: {e}", dst_path.display());
        });

        unsafe {
            ID3DBlob::release(code_blob);
            ID3DBlob::release(err_blob);
        }
    }

    unsafe {
        FreeLibrary(module);
    }
}
