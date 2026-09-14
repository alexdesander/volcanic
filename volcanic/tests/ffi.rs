#![cfg(feature = "core_1_0")]

use core::mem::{align_of, size_of};
use volcanic::*;

#[test]
fn enums_preserve_unknown_driver_values() {
    assert_eq!(size_of::<VkResult>(), size_of::<i32>());
    assert_eq!(align_of::<VkResult>(), align_of::<i32>());
    assert_eq!(VkResult::Success.as_raw(), 0);
    assert_eq!(VkResult::ErrorOutOfHostMemory.as_raw(), -1);
    for value in [i32::MIN, -123456, 123456, i32::MAX] {
        assert_eq!(VkResult::from_raw(value).as_raw(), value);
        assert_eq!(VkFormat::from_raw(value).as_raw(), value);
    }
}

#[test]
fn callbacks_can_be_null() {
    let callbacks = VkAllocationCallbacks {
        pUserData: core::ptr::null_mut(),
        pfnAllocation: None,
        pfnReallocation: None,
        pfnFree: None,
        pfnInternalAllocation: None,
        pfnInternalFree: None,
    };
    assert!(callbacks.pfnInternalAllocation.is_none());
    assert_eq!(
        size_of::<PFN_vkAllocationFunction>(),
        size_of::<*const ()>()
    );
    assert_eq!(
        size_of::<VkAllocationCallbacks>(),
        6 * size_of::<*const ()>()
    );
}

#[test]
fn array_parameters_use_pointers() {
    unsafe extern "system" fn blend(_: VkCommandBuffer, values: *const f32) {
        assert_eq!(unsafe { *values.add(3) }, 4.0);
    }
    let command: PFN_vkCmdSetBlendConstants = blend;
    unsafe { command(core::ptr::null_mut(), [1.0, 2.0, 3.0, 4.0].as_ptr()) };
}

#[cfg(feature = "loader")]
#[test]
#[should_panic(expected = "Vulkan command vkCmdSetBlendConstants is not loaded")]
fn missing_commands_identify_the_symbol() {
    unsafe {
        loader::CmdsDevice::default()
            .vkCmdSetBlendConstants(core::ptr::null_mut(), core::ptr::null());
    }
}

#[cfg(feature = "vk_khr_descriptor_update_template")]
#[test]
fn descriptor_update_template_handles_are_interchangeable() {
    let _: fn(&mut VkDescriptorUpdateTemplateKHR) -> &mut VkDescriptorUpdateTemplate =
        |handle| handle;
    let alias: VkDescriptorUpdateTemplateKHR = 42;
    let core: VkDescriptorUpdateTemplate = alias;
    assert_eq!(core, 42);
}

#[cfg(feature = "vk_khr_sampler_ycbcr_conversion")]
#[test]
fn sampler_conversion_handles_are_interchangeable() {
    let _: fn(&mut VkSamplerYcbcrConversionKHR) -> &mut VkSamplerYcbcrConversion = |handle| handle;
}

#[cfg(feature = "vk_ext_private_data")]
#[test]
fn private_data_handles_are_interchangeable() {
    let _: fn(&mut VkPrivateDataSlotEXT) -> &mut VkPrivateDataSlot = |handle| handle;
}

#[cfg(feature = "vk_khr_maintenance1")]
#[test]
fn promoted_result_aliases_keep_their_values() {
    assert_eq!(
        VkResult::ErrorOutOfPoolMemoryKhr,
        VkResult::ErrorOutOfPoolMemory
    );
    assert_eq!(VkResult::ErrorOutOfPoolMemoryKhr.as_raw(), -1_000_069_000);
}

#[cfg(feature = "vk_ext_load_store_op_none")]
#[test]
fn extension_enum_aliases_are_available_without_newer_core_features() {
    assert_eq!(VkAttachmentLoadOp::NoneExt, VkAttachmentLoadOp::None);
    assert_eq!(VkAttachmentStoreOp::NoneExt, VkAttachmentStoreOp::None);
    assert_eq!(VkAttachmentLoadOp::NoneExt.as_raw(), 1_000_400_000);
}
