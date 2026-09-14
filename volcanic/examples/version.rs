use std::error::Error;
use volcanic::{loader::CmdsGlobal, *};

fn main() -> Result<(), Box<dyn Error>> {
    let default_library = if cfg!(target_os = "windows") {
        "vulkan-1.dll"
    } else if cfg!(target_os = "macos") {
        "libvulkan.1.dylib"
    } else {
        "libvulkan.so.1"
    };
    let path = std::env::args_os()
        .nth(1)
        .unwrap_or_else(|| default_library.into());

    let library = unsafe { libloading::Library::new(path)? };
    let global = unsafe { CmdsGlobal::load(&library)? };
    let mut version = VK_API_VERSION_1_0;
    if let Some(enumerate_version) = global.vkEnumerateInstanceVersion {
        let result = unsafe { enumerate_version(&mut version) };
        if result != VkResult::Success {
            return Err(format!("vkEnumerateInstanceVersion failed: {result:?}").into());
        }
    }

    println!(
        "Supported instance API: Vulkan {}.{}.{}",
        VK_API_VERSION_MAJOR(version),
        VK_API_VERSION_MINOR(version),
        VK_API_VERSION_PATCH(version),
    );
    Ok(())
}
