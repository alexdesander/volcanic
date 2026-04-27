## What this project is about

`volcanic` is a small Rust crate for Vulkan bindings. Vulkan core versions and extensions are split into Cargo features, so you only compile the API surface you ask for.

For example, `core_1_0` enables Vulkan 1.0 types and commands, `core_1_3` pulls in the earlier core versions, and extension features like `vk_khr_surface` or `vk_khr_swapchain` expose the matching extension constants, structs, and function pointers.

Vulkan bitflags are emitted with the `bitflags` crate, and Vulkan enums are emitted as Rust enums.

## Example setup

Enable the loader plus the Vulkan pieces you want:

```toml
[dependencies]
volcanic = {
    path = "volcanic",
    features = ["loader", "core_1_0", "vk_khr_surface", "vk_khr_swapchain"]
}
libloading = "0.9"
```

Then load Vulkan with `libloading` and build command tables around the handles you create:

```rust
use volcanic::loader::{CmdsDevice, CmdsGlobal, CmdsInstance};

unsafe {
    let vulkan = libloading::Library::new("libvulkan.so.1")?;

    let global = CmdsGlobal::load(&vulkan)?;
    let instance = create_instance_with(&global)?;

    let instance_cmds = CmdsInstance::load(&vulkan, instance)?;
    let device = create_device_with(&instance_cmds)?;

    let device_cmds = CmdsDevice::load(&vulkan, instance, device)?;

    // Use instance_cmds for instance-level calls and device_cmds for device-level calls.
}
```

The feature gates only control what Rust items are compiled. You still need to check and enable Vulkan extensions at runtime when creating the instance or device.

## About codegen

The `codegen` crate was AI-written. It reads the Vulkan XML specs and regenerates the binding and loader source files.
