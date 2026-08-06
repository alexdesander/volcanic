use crate::ctype::Decl;
use crate::registry::{Command, EnumEntry, Registry, TypeDef};
use crate::select;
use indexmap::{IndexMap, IndexSet};

#[derive(Clone)]
struct ResolvedEnum {
    entry: EnumEntry,
    group_name: Option<String>,
    extension_number: Option<u32>,
    condition: select::FeatureExpr,
}

struct IndexedEnum {
    entry: EnumEntry,
    group_name: Option<String>,
    extension_number: Option<u32>,
}

#[derive(Clone)]
struct BitmaskInfo {
    bits_name: Option<String>,
    bits_ty: &'static str,
}

#[derive(Clone)]
struct FlagConstant {
    flags_type: String,
    assoc_name: String,
}

#[derive(Clone)]
struct RustEnumInfo {
    variants: Vec<RustEnumVariant>,
}

#[derive(Clone)]
struct RustEnumVariant {
    name: String,
    value: String,
    condition: select::FeatureExpr,
}

struct EmitModule {
    source_name: String,
    feature_name: String,
    prerequisite: select::FeatureExpr,
    guards: IndexSet<String>,
    types: IndexMap<String, select::FeatureExpr>,
    commands: IndexMap<String, select::FeatureExpr>,
    enums: IndexMap<String, ResolvedEnum>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CommandScope {
    Global,
    Instance,
    Device,
}

#[derive(Default)]
struct Ownership {
    types: IndexMap<String, select::FeatureExpr>,
    consts: IndexMap<String, select::FeatureExpr>,
    enums: IndexMap<String, select::FeatureExpr>,
}

pub struct Generated {
    pub lib_rs: String,
    pub loader_rs: String,
}

pub fn generate(vk: &Registry, video: &Registry) -> Generated {
    let selection = select::select_vulkan(vk, video);
    let enum_index = enum_index(vk, video, &selection);
    let mut modules = emit_modules(&selection, &enum_index);
    expand_module_dependencies(vk, video, &enum_index, &mut modules);
    let mut ctx = Context::new(vk, video, &modules);

    let mut out = generated_header();
    out.push('\n');
    out.push_str("#![allow(non_camel_case_types)]\n");
    out.push_str("#![allow(non_snake_case)]\n");
    out.push_str("#![allow(non_upper_case_globals)]\n");
    out.push_str("#![allow(unused_imports)]\n");
    out.push_str("#![allow(clippy::missing_safety_doc)]\n\n");
    out.push_str("pub use bitflags;\n\n");
    out.push_str("use core::ffi::{c_char, c_int, c_ulong, c_void};\n\n");

    emit_feature_requirement_errors(&mut out, vk, &modules);
    emit_native_types(&mut out, &mut ctx);

    for module in &modules {
        let module_start = out.len();
        out.push_str(&format!(
            "// ---- {} ---------------------------------------\n\n",
            module.source_name
        ));
        let item_start = out.len();

        emit_feature_extension_guards(&mut out, &mut ctx, &module.guards);
        emit_define_items(&mut out, &mut ctx, vk, &module.types);
        emit_define_items(&mut out, &mut ctx, video, &module.types);
        emit_type_aliases(&mut out, &mut ctx, video, false, &module.types);
        emit_type_aliases(&mut out, &mut ctx, vk, true, &module.types);
        emit_enum_constants(&mut out, &mut ctx, &module.enums);
        emit_records(&mut out, &mut ctx, video, false, &module.types);
        emit_records(&mut out, &mut ctx, vk, true, &module.types);
        emit_func_pointers(&mut out, &mut ctx, video, &module.types);
        emit_func_pointers(&mut out, &mut ctx, vk, &module.types);
        emit_command_pointers(&mut out, &mut ctx, vk, &module.commands);

        if out.len() == item_start {
            out.truncate(module_start);
        }
    }

    out.push_str("#[cfg(feature = \"loader\")]\n");
    out.push_str("pub mod loader;\n");

    let mut loader = generated_header();
    loader.push('\n');
    emit_loader_module(&mut loader, &ctx, vk);

    Generated {
        lib_rs: out,
        loader_rs: loader,
    }
}

struct Context {
    emitted_types: IndexSet<String>,
    emitted_consts: IndexSet<String>,
    emitted_flag_consts: IndexSet<String>,
    const_types: IndexMap<String, String>,
    ownership: Ownership,
    enum_widths: IndexMap<String, &'static str>,
    rust_enums: IndexMap<String, RustEnumInfo>,
    bitmasks: IndexMap<String, BitmaskInfo>,
    bit_enums_to_flags: IndexMap<String, String>,
    flag_constants: IndexMap<String, FlagConstant>,
    bitflag_macro_entries: IndexSet<String>,
    video_type_names: IndexSet<String>,
}

impl Context {
    fn new(vk: &Registry, video: &Registry, modules: &[EmitModule]) -> Self {
        let ownership = item_ownership(vk, video, modules);
        let mut enum_widths = IndexMap::new();
        for group in video.enum_groups.iter().chain(vk.enum_groups.iter()) {
            if let Some(name) = &group.name {
                let ty = match (group.kind.as_str(), group.bitwidth) {
                    ("bitmask", Some(64)) => "u64",
                    ("bitmask", _) => "u32",
                    ("enum", _) => "i32",
                    _ => "u32",
                };
                enum_widths.insert(name.clone(), ty);
            }
        }
        let bitmasks = bitmask_infos(vk);
        let bit_enums_to_flags = bit_enum_to_flags(vk, &bitmasks);
        let rust_enums = rust_enum_infos(vk, video, modules, &enum_widths, &bit_enums_to_flags);
        let (flag_constants, bitflag_macro_entries) =
            flag_constants(vk, modules, &bit_enums_to_flags);
        let video_type_names = video.types.iter().map(|ty| ty.name.clone()).collect();
        Self {
            emitted_types: IndexSet::new(),
            emitted_consts: IndexSet::new(),
            emitted_flag_consts: IndexSet::new(),
            const_types: IndexMap::new(),
            ownership,
            enum_widths,
            rust_enums,
            bitmasks,
            bit_enums_to_flags,
            flag_constants,
            bitflag_macro_entries,
            video_type_names,
        }
    }

    fn type_condition(&self, name: &str) -> &select::FeatureExpr {
        self.ownership
            .types
            .get(name)
            .unwrap_or_else(|| panic!("type {name} has no feature owner"))
    }

    fn type_condition_opt(&self, name: &str) -> Option<&select::FeatureExpr> {
        self.ownership.types.get(name)
    }

    fn const_condition(&self, name: &str) -> &select::FeatureExpr {
        self.ownership
            .consts
            .get(name)
            .unwrap_or_else(|| panic!("constant {name} has no feature owner"))
    }

    fn enum_condition(&self, name: &str) -> &select::FeatureExpr {
        self.ownership
            .enums
            .get(name)
            .unwrap_or_else(|| panic!("enum entry {name} has no feature owner"))
    }
}

fn item_ownership(vk: &Registry, video: &Registry, modules: &[EmitModule]) -> Ownership {
    let mut ownership = Ownership::default();
    let mut types: IndexMap<&str, Vec<&TypeDef>> = IndexMap::new();
    let enum_groups: IndexMap<_, _> = video
        .enum_groups
        .iter()
        .chain(vk.enum_groups.iter())
        .filter_map(|group| group.name.as_deref().map(|name| (name, group)))
        .collect();
    let commands: IndexMap<_, _> = vk
        .commands
        .iter()
        .map(|command| (command.name.as_str(), command))
        .collect();

    for ty in video.types.iter().chain(vk.types.iter()) {
        types.entry(ty.name.as_str()).or_default().push(ty);
    }

    for module in modules {
        let feature = select::FeatureExpr::feature(&module.feature_name);

        for guard in &module.guards {
            add_owner(&mut ownership.consts, guard, feature.clone());
        }

        for (name, condition) in &module.types {
            if is_native(name) {
                add_owner(&mut ownership.types, name, condition.clone());
            }
            if let Some(defs) = types.get(name.as_str()) {
                for ty in defs {
                    add_type_owners(&mut ownership, &enum_groups, ty, condition);
                }
            }
        }

        for (command_name, condition) in &module.commands {
            add_owner(
                &mut ownership.types,
                &format!("PFN_{command_name}"),
                condition.clone(),
            );
            let command = commands
                .get(command_name.as_str())
                .copied()
                .unwrap_or_else(|| panic!("unknown command {command_name}"));
            let signature = resolve_command_signature(command, &commands);
            if let Some(proto) = &signature.proto {
                add_decl_owners(&mut ownership, proto, condition);
            }
            for param in &signature.params {
                add_decl_owners(&mut ownership, param, condition);
            }
        }

        for resolved in module.enums.values() {
            add_owner(
                &mut ownership.enums,
                &resolved.entry.name,
                resolved.condition.clone(),
            );
            add_owner(
                &mut ownership.consts,
                &resolved.entry.name,
                resolved.condition.clone(),
            );
        }
    }

    ownership
}

fn add_type_owners(
    ownership: &mut Ownership,
    enum_groups: &IndexMap<&str, &crate::registry::EnumGroup>,
    ty: &TypeDef,
    condition: &select::FeatureExpr,
) {
    if !select::api_matches(ty.api.as_deref()) {
        return;
    }

    if ty.category == "define" {
        add_owner(&mut ownership.consts, &ty.name, condition.clone());
        return;
    }

    add_owner(&mut ownership.types, &ty.name, condition.clone());

    if ty.category == "handle"
        && !ty
            .handle_macro
            .as_deref()
            .is_some_and(|name| name == "VK_DEFINE_NON_DISPATCHABLE_HANDLE")
    {
        add_owner(
            &mut ownership.types,
            &format!("{}_T", ty.name),
            condition.clone(),
        );
    }

    if ty.category == "enum" {
        add_enum_group_owners(ownership, enum_groups, &ty.name, condition);
    }

    if ty.category == "bitmask"
        && let Some(bits_name) = ty.bitvalues.as_deref().or(ty.requires.as_deref())
    {
        add_enum_group_owners(ownership, enum_groups, bits_name, condition);
    }

    if let Some(decl) = &ty.underlying_decl {
        add_decl_owners(ownership, decl, condition);
    }
    for member in &ty.members {
        add_decl_owners(ownership, member, condition);
    }
    if let Some(func) = &ty.func {
        add_decl_owners(ownership, &func.proto, condition);
        for param in &func.params {
            add_decl_owners(ownership, param, condition);
        }
    }
}

fn add_enum_group_owners(
    ownership: &mut Ownership,
    enum_groups: &IndexMap<&str, &crate::registry::EnumGroup>,
    group_name: &str,
    condition: &select::FeatureExpr,
) {
    let Some(group) = enum_groups.get(group_name).copied() else {
        return;
    };
    for entry in &group.entries {
        if select::api_matches(entry.api.as_deref()) {
            add_owner(&mut ownership.enums, &entry.name, condition.clone());
            add_owner(&mut ownership.consts, &entry.name, condition.clone());
        }
    }
}

fn add_decl_owners(ownership: &mut Ownership, decl: &Decl, condition: &select::FeatureExpr) {
    if select::api_matches(decl.api.as_deref()) && is_native(&decl.base) {
        add_owner(&mut ownership.types, &decl.base, condition.clone());
    }
}

fn add_owner(
    map: &mut IndexMap<String, select::FeatureExpr>,
    name: &str,
    condition: select::FeatureExpr,
) {
    select::insert_condition(map, name, condition);
}

fn rust_enum_infos(
    vk: &Registry,
    video: &Registry,
    modules: &[EmitModule],
    enum_widths: &IndexMap<String, &'static str>,
    bit_enums_to_flags: &IndexMap<String, String>,
) -> IndexMap<String, RustEnumInfo> {
    let real_groups = real_enum_group_names(vk, video, bit_enums_to_flags);
    let mut infos = IndexMap::new();
    let mut seen_entries: IndexMap<String, IndexSet<String>> = IndexMap::new();
    let mut seen_variants: IndexMap<String, IndexMap<String, String>> = IndexMap::new();
    let mut seen_values: IndexMap<String, IndexMap<String, String>> = IndexMap::new();

    for module in modules {
        for resolved in module.enums.values() {
            let Some(group_name) = &resolved.group_name else {
                continue;
            };
            if !real_groups.contains(group_name) {
                continue;
            }
            insert_rust_enum_variant(
                &mut infos,
                &mut seen_entries,
                &mut seen_variants,
                &mut seen_values,
                enum_widths,
                group_name,
                &resolved.entry,
                resolved.extension_number,
                &resolved.condition,
            );
        }
    }

    infos
}

fn real_enum_group_names(
    vk: &Registry,
    video: &Registry,
    bit_enums_to_flags: &IndexMap<String, String>,
) -> IndexSet<String> {
    video
        .enum_groups
        .iter()
        .chain(vk.enum_groups.iter())
        .filter(|group| group.kind == "enum")
        .filter_map(|group| group.name.as_ref())
        .filter(|name| !bit_enums_to_flags.contains_key(*name))
        .cloned()
        .collect()
}

fn insert_rust_enum_variant(
    infos: &mut IndexMap<String, RustEnumInfo>,
    seen_entries: &mut IndexMap<String, IndexSet<String>>,
    seen_variants: &mut IndexMap<String, IndexMap<String, String>>,
    seen_values: &mut IndexMap<String, IndexMap<String, String>>,
    enum_widths: &IndexMap<String, &'static str>,
    group_name: &str,
    entry: &EnumEntry,
    extension_number: Option<u32>,
    condition: &select::FeatureExpr,
) {
    if !select::api_matches(entry.api.as_deref()) || entry.alias.is_some() {
        return;
    }
    if !seen_entries
        .entry(group_name.to_string())
        .or_default()
        .insert(entry.name.clone())
    {
        if let Some(info) = infos.get_mut(group_name)
            && let Some(variant) = info.variants.iter_mut().find(|variant| {
                variant.value
                    == const_value_from_widths(
                        enum_widths,
                        entry,
                        Some(group_name),
                        extension_number,
                    )
            })
        {
            variant.condition =
                select::FeatureExpr::any([variant.condition.clone(), condition.clone()]);
        }
        return;
    }

    let variant_name = enum_variant_name(group_name, &entry.name);
    let value = const_value_from_widths(enum_widths, entry, Some(group_name), extension_number);

    if let Some(existing) = seen_variants
        .entry(group_name.to_string())
        .or_default()
        .insert(variant_name.clone(), entry.name.clone())
    {
        panic!(
            "enum {group_name} generates duplicate Rust variant {variant_name} for {existing} and {}",
            entry.name
        );
    }
    if let Some(existing) = seen_values
        .entry(group_name.to_string())
        .or_default()
        .insert(value.clone(), entry.name.clone())
    {
        panic!(
            "enum {group_name} has duplicate discriminant {value} for {existing} and {}",
            entry.name
        );
    }

    infos
        .entry(group_name.to_string())
        .or_insert_with(|| RustEnumInfo {
            variants: Vec::new(),
        })
        .variants
        .push(RustEnumVariant {
            name: variant_name,
            value,
            condition: condition.clone(),
        });
}

fn bitmask_infos(vk: &Registry) -> IndexMap<String, BitmaskInfo> {
    let mut infos = IndexMap::new();
    for ty in &vk.types {
        if ty.category == "bitmask" && ty.alias.is_none() && select::api_matches(ty.api.as_deref())
        {
            infos.insert(
                ty.name.clone(),
                BitmaskInfo {
                    bits_name: ty.bitvalues.clone().or_else(|| ty.requires.clone()),
                    bits_ty: bitmask_bits_ty(ty.underlying_type.as_deref()),
                },
            );
        }
    }
    infos
}

fn bit_enum_to_flags(
    vk: &Registry,
    bitmasks: &IndexMap<String, BitmaskInfo>,
) -> IndexMap<String, String> {
    let mut map = IndexMap::new();
    for (flags_name, info) in bitmasks {
        if let Some(bits_name) = &info.bits_name {
            map.entry(bits_name.clone())
                .or_insert_with(|| flags_name.clone());
        }
    }

    let enum_aliases: IndexMap<_, _> = vk
        .types
        .iter()
        .filter(|ty| ty.category == "enum")
        .filter_map(|ty| {
            ty.alias
                .as_ref()
                .map(|alias| (ty.name.clone(), alias.clone()))
        })
        .collect();

    loop {
        let mut changed = false;
        for (name, alias) in &enum_aliases {
            if map.contains_key(name) {
                continue;
            }
            if let Some(flags_name) = map.get(alias).cloned() {
                map.insert(name.clone(), flags_name);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    map
}

fn flag_constants(
    vk: &Registry,
    modules: &[EmitModule],
    bit_enums_to_flags: &IndexMap<String, String>,
) -> (IndexMap<String, FlagConstant>, IndexSet<String>) {
    let mut constants = IndexMap::new();
    let mut macro_entries = IndexSet::new();
    let mut used_names: IndexMap<String, IndexSet<String>> = IndexMap::new();

    for group in &vk.enum_groups {
        let Some(group_name) = &group.name else {
            continue;
        };
        let Some(flags_type) = bit_enums_to_flags.get(group_name) else {
            continue;
        };
        if group.kind != "bitmask" {
            continue;
        }
        for entry in &group.entries {
            if !select::api_matches(entry.api.as_deref()) {
                continue;
            }
            insert_flag_constant(
                &mut constants,
                &mut used_names,
                flags_type,
                group_name,
                &entry.name,
            );
            macro_entries.insert(entry.name.clone());
        }
    }

    for module in modules {
        for resolved in module.enums.values() {
            let Some(group_name) = &resolved.group_name else {
                continue;
            };
            let Some(flags_type) = bit_enums_to_flags.get(group_name) else {
                continue;
            };
            if !select::api_matches(resolved.entry.api.as_deref()) {
                continue;
            }
            insert_flag_constant(
                &mut constants,
                &mut used_names,
                flags_type,
                group_name,
                &resolved.entry.name,
            );
        }
    }

    (constants, macro_entries)
}

fn insert_flag_constant(
    constants: &mut IndexMap<String, FlagConstant>,
    used_names: &mut IndexMap<String, IndexSet<String>>,
    flags_type: &str,
    group_name: &str,
    enum_name: &str,
) {
    if constants.contains_key(enum_name) {
        return;
    }

    let proposed = flag_assoc_name(group_name, enum_name);
    let used = used_names.entry(flags_type.to_string()).or_default();
    let assoc_name = if used.insert(proposed.clone()) {
        proposed
    } else {
        let fallback = full_flag_assoc_name(enum_name);
        if used.insert(fallback.clone()) {
            fallback
        } else {
            let mut idx = 2usize;
            loop {
                let name = format!("{fallback}_{idx}");
                if used.insert(name.clone()) {
                    break name;
                }
                idx += 1;
            }
        }
    };

    constants.insert(
        enum_name.to_string(),
        FlagConstant {
            flags_type: flags_type.to_string(),
            assoc_name,
        },
    );
}

fn bitmask_bits_ty(base: Option<&str>) -> &'static str {
    match base.unwrap_or("VkFlags") {
        "VkFlags64" | "uint64_t" => "u64",
        _ => "u32",
    }
}

fn flag_assoc_name(group_name: &str, enum_name: &str) -> String {
    let group_prefix = bitflag_group_prefix(group_name);
    let mut name = enum_name
        .strip_prefix("VK_")
        .unwrap_or(enum_name)
        .to_string();
    if let Some(rest) = name.strip_prefix(&format!("{group_prefix}_")) {
        name = rest.to_string();
    }
    trim_bit_suffix(&name)
}

fn full_flag_assoc_name(enum_name: &str) -> String {
    trim_bit_suffix(enum_name.strip_prefix("VK_").unwrap_or(enum_name))
}

fn enum_variant_name(group_name: &str, enum_name: &str) -> String {
    let mut name = enum_name
        .strip_prefix("VK_")
        .unwrap_or(enum_name)
        .to_string();
    let group = group_name.strip_prefix("Vk").unwrap_or(group_name);
    let mut group_words: Vec<String> = camel_to_upper_snake(group)
        .split('_')
        .filter(|word| !word.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    let mut suffix_words = Vec::new();
    while group_words
        .last()
        .is_some_and(|word| is_vendor_suffix(word))
    {
        suffix_words.push(group_words.pop().unwrap());
    }

    if !group_words.is_empty() {
        let prefix = group_words.join("_");
        if let Some(rest) = name.strip_prefix(&format!("{prefix}_")) {
            name = rest.to_string();
        }
    }

    for suffix in suffix_words.iter().rev() {
        if let Some(rest) = name.strip_suffix(&format!("_{suffix}")) {
            name = rest.to_string();
        }
    }

    upper_snake_to_upper_camel(&name)
}

fn is_vendor_suffix(word: &str) -> bool {
    matches!(
        word,
        "AMD"
            | "AMDX"
            | "ANDROID"
            | "ARM"
            | "EXT"
            | "FUCHSIA"
            | "GGP"
            | "GOOGLE"
            | "HUAWEI"
            | "IMG"
            | "INTEL"
            | "KHR"
            | "LUNARG"
            | "MESA"
            | "MSFT"
            | "MVK"
            | "NN"
            | "NV"
            | "NVX"
            | "OHOS"
            | "QCOM"
            | "QNX"
            | "SEC"
            | "VALVE"
    )
}

fn upper_snake_to_upper_camel(name: &str) -> String {
    let mut out = String::new();
    for word in name.split('_').filter(|word| !word.is_empty()) {
        out.push_str(&upper_snake_word_to_upper_camel(word));
    }
    if out.is_empty() {
        out.push_str("Empty");
    }
    if out.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        out.insert(0, '_');
    }
    out
}

fn upper_snake_word_to_upper_camel(word: &str) -> String {
    if word.bytes().any(|b| b.is_ascii_digit()) {
        return word.to_ascii_uppercase();
    }

    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::new();
    out.push(first.to_ascii_uppercase());
    for ch in chars {
        out.push(ch.to_ascii_lowercase());
    }
    out
}

fn trim_bit_suffix(name: &str) -> String {
    let mut name = if let Some(rest) = name.strip_suffix("_BIT") {
        rest.to_string()
    } else if let Some((left, right)) = name.split_once("_BIT_") {
        format!("{left}_{right}")
    } else {
        name.to_string()
    };
    if name.is_empty() {
        name.push_str("EMPTY");
    }
    if name.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        name.insert(0, '_');
    }
    name
}

fn bitflag_group_prefix(group_name: &str) -> String {
    let name = group_name.strip_prefix("Vk").unwrap_or(group_name);
    let Some(idx) = name.find("FlagBits") else {
        return camel_to_upper_snake(name);
    };
    let before = &name[..idx];
    let after = &name[idx + "FlagBits".len()..];
    let digits: String = after.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    let mut prefix = camel_to_upper_snake(before);
    if !digits.is_empty() {
        prefix.push('_');
        prefix.push_str(&digits);
    }
    prefix
}

fn camel_to_upper_snake(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::new();
    for (idx, ch) in chars.iter().copied().enumerate() {
        if idx > 0 && ch.is_ascii_uppercase() {
            let prev = chars[idx - 1];
            let next = chars.get(idx + 1).copied();
            if prev.is_ascii_lowercase()
                || prev.is_ascii_digit()
                || (prev.is_ascii_uppercase() && next.is_some_and(|n| n.is_ascii_lowercase()))
            {
                out.push('_');
            }
        }
        out.push(ch.to_ascii_uppercase());
    }
    out
}

fn generated_header() -> String {
    let mut out = String::new();
    out.push_str("// This file is @generated by the volcanic codegen crate.\n");
    out.push_str("// Run `cargo run -p codegen` from the repository root to update it.\n");
    out
}

fn emit_feature_requirement_errors(out: &mut String, vk: &Registry, modules: &[EmitModule]) {
    let extensions: IndexMap<_, _> = vk
        .extensions
        .iter()
        .map(|extension| (extension.name.as_str(), extension))
        .collect();
    let known_features: IndexSet<_> = modules
        .iter()
        .map(|module| module.feature_name.clone())
        .collect();

    let start = out.len();
    section(out, "Feature requirements");
    for module in modules {
        let Some(extension) = extensions.get(module.source_name.as_str()).copied() else {
            continue;
        };
        let requirement =
            select::extension_requirement_expr(extension.depends.as_deref(), &known_features);
        if requirement == select::FeatureExpr::True {
            continue;
        }

        let cfg = requirement.cfg_expr();
        let description = requirement.description();
        out.push_str(&format!(
            "#[cfg(all(feature = \"{}\", not({cfg})))]\n",
            module.feature_name
        ));
        out.push_str(&format!(
            "compile_error!(\"feature `{}` requires {description}\");\n",
            module.feature_name
        ));
    }

    if out.len() == start + "// Feature requirements\n".len() {
        out.truncate(start);
    } else {
        out.push('\n');
    }
}

fn enum_index(
    vk: &Registry,
    video: &Registry,
    selection: &select::Selection,
) -> IndexMap<String, IndexedEnum> {
    let mut index = IndexMap::new();
    for group in video.enum_groups.iter().chain(vk.enum_groups.iter()) {
        for entry in &group.entries {
            index
                .entry(entry.name.clone())
                .or_insert_with(|| IndexedEnum {
                    entry: entry.clone(),
                    group_name: group
                        .name
                        .as_deref()
                        .filter(|name| *name != "API Constants")
                        .map(ToOwned::to_owned),
                    extension_number: None,
                });
        }
    }
    for module in &selection.modules {
        for required in &module.enums {
            if required.entry.value.is_some()
                || required.entry.bitpos.is_some()
                || required.entry.offset.is_some()
                || required.entry.alias.is_some()
            {
                index
                    .entry(required.entry.name.clone())
                    .or_insert_with(|| IndexedEnum {
                        group_name: required.entry.extends.clone(),
                        entry: required.entry.clone(),
                        extension_number: required.extension_number,
                    });
            }
        }
    }
    index
}

fn resolve_required_enums(
    required: &[select::RequiredEnum],
    enum_index: &IndexMap<String, IndexedEnum>,
) -> IndexMap<String, ResolvedEnum> {
    let mut enums = IndexMap::new();
    for required in required {
        let resolved = if required.entry.value.is_some()
            || required.entry.bitpos.is_some()
            || required.entry.offset.is_some()
            || required.entry.alias.is_some()
        {
            ResolvedEnum {
                group_name: required.entry.extends.clone(),
                entry: required.entry.clone(),
                extension_number: required.extension_number,
                condition: required.condition.clone(),
            }
        } else {
            let indexed = enum_index
                .get(&required.entry.name)
                .unwrap_or_else(|| panic!("unknown required enum {}", required.entry.name));
            ResolvedEnum {
                entry: indexed.entry.clone(),
                group_name: indexed.group_name.clone(),
                extension_number: indexed.extension_number.or(required.extension_number),
                condition: required.condition.clone(),
            }
        };
        insert_resolved_enum(&mut enums, resolved);
    }
    enums
}

fn emit_modules(
    selection: &select::Selection,
    enum_index: &IndexMap<String, IndexedEnum>,
) -> Vec<EmitModule> {
    selection
        .modules
        .iter()
        .map(|module| EmitModule {
            source_name: module.source_name.clone(),
            feature_name: module.rust_name.clone(),
            prerequisite: module.prerequisite.clone(),
            guards: module.guards.clone(),
            types: module.types.clone(),
            commands: module.commands.clone(),
            enums: resolve_required_enums(&module.enums, enum_index),
        })
        .collect()
}

fn insert_resolved_enum(
    enums: &mut IndexMap<String, ResolvedEnum>,
    resolved: ResolvedEnum,
) -> bool {
    if let Some(existing) = enums.get_mut(&resolved.entry.name) {
        let condition = select::FeatureExpr::any([existing.condition.clone(), resolved.condition]);
        let changed = existing.condition != condition;
        existing.condition = condition;
        if existing.group_name.is_none() {
            existing.group_name = resolved.group_name;
        }
        if existing.extension_number.is_none() {
            existing.extension_number = resolved.extension_number;
        }
        changed
    } else {
        enums.insert(resolved.entry.name.clone(), resolved);
        true
    }
}

fn expand_module_dependencies(
    vk: &Registry,
    video: &Registry,
    enum_index: &IndexMap<String, IndexedEnum>,
    modules: &mut [EmitModule],
) {
    let mut type_defs: IndexMap<&str, Vec<&TypeDef>> = IndexMap::new();
    for ty in video.types.iter().chain(vk.types.iter()) {
        type_defs.entry(&ty.name).or_default().push(ty);
    }
    let enum_groups: IndexMap<_, _> = video
        .enum_groups
        .iter()
        .chain(vk.enum_groups.iter())
        .filter_map(|group| group.name.as_deref().map(|name| (name, group)))
        .collect();
    let commands: IndexMap<_, _> = vk
        .commands
        .iter()
        .map(|command| (command.name.as_str(), command))
        .collect();
    let bitmasks = bitmask_infos(vk);
    let bit_enums_to_flags = bit_enum_to_flags(vk, &bitmasks);
    let mut available_types = IndexMap::new();
    let mut available_enums = IndexMap::new();
    for module in modules.iter() {
        for (name, condition) in &module.types {
            select::insert_condition(&mut available_types, name, condition.clone());
        }
        for resolved in module.enums.values() {
            select::insert_condition(
                &mut available_enums,
                &resolved.entry.name,
                resolved.condition.clone(),
            );
        }
    }

    for module in modules {
        loop {
            let mut type_additions = Vec::new();
            let mut enum_additions = Vec::new();

            for (name, condition) in module.types.clone() {
                let Some(defs) = type_defs.get(name.as_str()) else {
                    continue;
                };
                for ty in defs {
                    if !select::api_matches(ty.api.as_deref()) {
                        continue;
                    }
                    if let Some(alias) = &ty.alias {
                        add_type_dependency(&mut type_additions, &type_defs, alias, &condition);
                    }
                    if let Some(base) = &ty.underlying_type {
                        add_type_dependency(&mut type_additions, &type_defs, base, &condition);
                    }
                    if let Some(decl) = &ty.underlying_decl {
                        add_decl_dependencies(
                            &mut type_additions,
                            &mut enum_additions,
                            &type_defs,
                            enum_index,
                            decl,
                            &condition,
                        );
                    }
                    for member in &ty.members {
                        add_decl_dependencies(
                            &mut type_additions,
                            &mut enum_additions,
                            &type_defs,
                            enum_index,
                            member,
                            &condition,
                        );
                    }
                    if let Some(func) = &ty.func {
                        add_decl_dependencies(
                            &mut type_additions,
                            &mut enum_additions,
                            &type_defs,
                            enum_index,
                            &func.proto,
                            &condition,
                        );
                        for param in &func.params {
                            add_decl_dependencies(
                                &mut type_additions,
                                &mut enum_additions,
                                &type_defs,
                                enum_index,
                                param,
                                &condition,
                            );
                        }
                    }
                    if let Some(required) = ty.requires.as_deref() {
                        add_type_dependency(&mut type_additions, &type_defs, required, &condition);
                    }
                    if ty.category == "enum" {
                        if let Some(flags_type) = bit_enums_to_flags.get(&ty.name) {
                            add_type_dependency(
                                &mut type_additions,
                                &type_defs,
                                flags_type,
                                &condition,
                            );
                        }
                        add_enum_group_dependencies(
                            &mut enum_additions,
                            &enum_groups,
                            &ty.name,
                            &condition,
                        );
                    }
                    if ty.category == "bitmask"
                        && let Some(bits_name) = ty.bitvalues.as_deref().or(ty.requires.as_deref())
                    {
                        add_enum_group_dependencies(
                            &mut enum_additions,
                            &enum_groups,
                            bits_name,
                            &condition,
                        );
                    }
                }
            }

            for (name, condition) in module.commands.clone() {
                let command = commands
                    .get(name.as_str())
                    .copied()
                    .unwrap_or_else(|| panic!("unknown command {name}"));
                let signature = resolve_command_signature(command, &commands);
                if let Some(proto) = &signature.proto {
                    add_decl_dependencies(
                        &mut type_additions,
                        &mut enum_additions,
                        &type_defs,
                        enum_index,
                        proto,
                        &condition,
                    );
                }
                for param in &signature.params {
                    add_decl_dependencies(
                        &mut type_additions,
                        &mut enum_additions,
                        &type_defs,
                        enum_index,
                        param,
                        &condition,
                    );
                }
            }

            for resolved in module.enums.values() {
                if let Some(group_name) = &resolved.group_name {
                    add_type_dependency(
                        &mut type_additions,
                        &type_defs,
                        group_name,
                        &resolved.condition,
                    );
                    if let Some(flags_type) = bit_enums_to_flags.get(group_name) {
                        add_type_dependency(
                            &mut type_additions,
                            &type_defs,
                            flags_type,
                            &resolved.condition,
                        );
                    }
                }
                if let Some(alias) = &resolved.entry.alias
                    && let Some(indexed) = enum_index.get(alias)
                {
                    enum_additions.push(ResolvedEnum {
                        entry: indexed.entry.clone(),
                        group_name: indexed.group_name.clone(),
                        extension_number: indexed.extension_number,
                        condition: resolved.condition.clone(),
                    });
                }
            }

            let mut changed = false;
            for (name, condition) in type_additions {
                let valid_condition =
                    select::FeatureExpr::all([condition.clone(), module.prerequisite.clone()]);
                if available_types
                    .get(&name)
                    .is_some_and(|available| valid_condition.implies(available))
                {
                    continue;
                }
                changed |= select::insert_condition(&mut module.types, &name, condition.clone());
                select::insert_condition(&mut available_types, &name, condition);
            }
            for resolved in enum_additions {
                let valid_condition = select::FeatureExpr::all([
                    resolved.condition.clone(),
                    module.prerequisite.clone(),
                ]);
                if available_enums
                    .get(&resolved.entry.name)
                    .is_some_and(|available| valid_condition.implies(available))
                {
                    continue;
                }
                select::insert_condition(
                    &mut available_enums,
                    &resolved.entry.name,
                    resolved.condition.clone(),
                );
                changed |= insert_resolved_enum(&mut module.enums, resolved);
            }
            if !changed {
                break;
            }
        }
    }
}

fn add_type_dependency(
    additions: &mut Vec<(String, select::FeatureExpr)>,
    type_defs: &IndexMap<&str, Vec<&TypeDef>>,
    name: &str,
    condition: &select::FeatureExpr,
) {
    if type_defs.contains_key(name) || is_native(name) {
        additions.push((name.to_string(), condition.clone()));
    }
}

fn add_decl_dependencies(
    type_additions: &mut Vec<(String, select::FeatureExpr)>,
    enum_additions: &mut Vec<ResolvedEnum>,
    type_defs: &IndexMap<&str, Vec<&TypeDef>>,
    enum_index: &IndexMap<String, IndexedEnum>,
    decl: &Decl,
    condition: &select::FeatureExpr,
) {
    if !select::api_matches(decl.api.as_deref()) {
        return;
    }
    add_type_dependency(type_additions, type_defs, &decl.base, condition);
    for dimension in &decl.arrays {
        for name in dimension.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_') {
            if let Some(indexed) = enum_index.get(name) {
                enum_additions.push(ResolvedEnum {
                    entry: indexed.entry.clone(),
                    group_name: indexed.group_name.clone(),
                    extension_number: indexed.extension_number,
                    condition: condition.clone(),
                });
            }
        }
    }
}

fn add_enum_group_dependencies(
    additions: &mut Vec<ResolvedEnum>,
    enum_groups: &IndexMap<&str, &crate::registry::EnumGroup>,
    group_name: &str,
    condition: &select::FeatureExpr,
) {
    let Some(group) = enum_groups.get(group_name).copied() else {
        return;
    };
    for entry in &group.entries {
        if select::api_matches(entry.api.as_deref()) {
            additions.push(ResolvedEnum {
                entry: entry.clone(),
                group_name: Some(group_name.to_string()),
                extension_number: None,
                condition: condition.clone(),
            });
        }
    }
}

fn emit_native_types(out: &mut String, ctx: &mut Context) {
    section(out, "Native platform types");
    for (name, ty) in native_types() {
        if ctx.type_condition_opt(name).is_none() {
            continue;
        }
        emit_type(out, ctx, name, &format!("pub type {name} = {ty};\n"));
    }
    out.push('\n');
}

fn emit_define_items(
    out: &mut String,
    ctx: &mut Context,
    registry: &Registry,
    names: &IndexMap<String, select::FeatureExpr>,
) {
    let start = out.len();
    section(out, "Define helpers and constants");
    for ty in &registry.types {
        if ty.category != "define" || !names.contains_key(&ty.name) {
            continue;
        }
        match ty.name.as_str() {
            "VK_MAKE_VERSION" => emit_define_fn(
                out,
                ctx,
                "VK_MAKE_VERSION",
                "pub const fn VK_MAKE_VERSION(major: u32, minor: u32, patch: u32) -> u32 {\n    (major << 22) | (minor << 12) | patch\n}\n",
            ),
            "VK_VERSION_MAJOR" => emit_define_fn(
                out,
                ctx,
                "VK_VERSION_MAJOR",
                "pub const fn VK_VERSION_MAJOR(version: u32) -> u32 { version >> 22 }\n",
            ),
            "VK_VERSION_MINOR" => emit_define_fn(
                out,
                ctx,
                "VK_VERSION_MINOR",
                "pub const fn VK_VERSION_MINOR(version: u32) -> u32 { (version >> 12) & 0x3ff }\n",
            ),
            "VK_VERSION_PATCH" => emit_define_fn(
                out,
                ctx,
                "VK_VERSION_PATCH",
                "pub const fn VK_VERSION_PATCH(version: u32) -> u32 { version & 0xfff }\n",
            ),
            "VK_MAKE_API_VERSION" => emit_define_fn(
                out,
                ctx,
                "VK_MAKE_API_VERSION",
                "pub const fn VK_MAKE_API_VERSION(variant: u32, major: u32, minor: u32, patch: u32) -> u32 {\n    (variant << 29) | (major << 22) | (minor << 12) | patch\n}\n",
            ),
            "VK_API_VERSION_VARIANT" => emit_define_fn(
                out,
                ctx,
                "VK_API_VERSION_VARIANT",
                "pub const fn VK_API_VERSION_VARIANT(version: u32) -> u32 { version >> 29 }\n",
            ),
            "VK_API_VERSION_MAJOR" => emit_define_fn(
                out,
                ctx,
                "VK_API_VERSION_MAJOR",
                "pub const fn VK_API_VERSION_MAJOR(version: u32) -> u32 { (version >> 22) & 0x7f }\n",
            ),
            "VK_API_VERSION_MINOR" => emit_define_fn(
                out,
                ctx,
                "VK_API_VERSION_MINOR",
                "pub const fn VK_API_VERSION_MINOR(version: u32) -> u32 { (version >> 12) & 0x3ff }\n",
            ),
            "VK_API_VERSION_PATCH" => emit_define_fn(
                out,
                ctx,
                "VK_API_VERSION_PATCH",
                "pub const fn VK_API_VERSION_PATCH(version: u32) -> u32 { version & 0xfff }\n",
            ),
            "VK_MAKE_VIDEO_STD_VERSION" => emit_define_fn(
                out,
                ctx,
                "VK_MAKE_VIDEO_STD_VERSION",
                "pub const fn VK_MAKE_VIDEO_STD_VERSION(major: u32, minor: u32, patch: u32) -> u32 {\n    (major << 22) | (minor << 12) | patch\n}\n",
            ),
            "VK_API_VERSION_1_0" => emit_const(
                out,
                ctx,
                "VK_API_VERSION_1_0",
                "u32",
                "VK_MAKE_API_VERSION(0, 1, 0, 0)",
            ),
            "VK_API_VERSION_1_1" => emit_const(
                out,
                ctx,
                "VK_API_VERSION_1_1",
                "u32",
                "VK_MAKE_API_VERSION(0, 1, 1, 0)",
            ),
            "VK_API_VERSION_1_2" => emit_const(
                out,
                ctx,
                "VK_API_VERSION_1_2",
                "u32",
                "VK_MAKE_API_VERSION(0, 1, 2, 0)",
            ),
            "VK_API_VERSION_1_3" => emit_const(
                out,
                ctx,
                "VK_API_VERSION_1_3",
                "u32",
                "VK_MAKE_API_VERSION(0, 1, 3, 0)",
            ),
            "VK_API_VERSION_1_4" => emit_const(
                out,
                ctx,
                "VK_API_VERSION_1_4",
                "u32",
                "VK_MAKE_API_VERSION(0, 1, 4, 0)",
            ),
            "VK_HEADER_VERSION" => {
                let header = find_define_number(registry, "VK_HEADER_VERSION");
                emit_const(out, ctx, "VK_HEADER_VERSION", "u32", &header);
            }
            "VK_HEADER_VERSION_COMPLETE" => emit_const(
                out,
                ctx,
                "VK_HEADER_VERSION_COMPLETE",
                "u32",
                "VK_MAKE_API_VERSION(0, 1, 4, VK_HEADER_VERSION)",
            ),
            "VK_NULL_HANDLE" => emit_const(out, ctx, "VK_NULL_HANDLE", "u64", "0"),
            name if name.starts_with("VK_STD_VULKAN_VIDEO_CODEC_")
                && name.ends_with("_API_VERSION_1_0_0") =>
            {
                emit_const(out, ctx, name, "u32", "VK_MAKE_VIDEO_STD_VERSION(1, 0, 0)");
            }
            _ => {}
        }
    }
    if out.len() == start + "// Define helpers and constants\n".len() {
        out.truncate(start);
    } else {
        out.push('\n');
    }
}

fn emit_feature_extension_guards(out: &mut String, ctx: &mut Context, guards: &IndexSet<String>) {
    section(out, "Feature and extension guards");
    let start = out.len();
    for name in guards {
        emit_const(out, ctx, name, "u32", "1");
    }
    if out.len() == start {
        let section_len = "// Feature and extension guards\n".len();
        out.truncate(out.len() - section_len);
    } else {
        out.push('\n');
    }
}

fn emit_type_aliases(
    out: &mut String,
    ctx: &mut Context,
    registry: &Registry,
    is_vk: bool,
    names: &IndexMap<String, select::FeatureExpr>,
) {
    let start = out.len();
    section(out, if is_vk { "Vulkan types" } else { "Video types" });
    for ty in &registry.types {
        if !names.contains_key(&ty.name)
            || !select::api_matches(ty.api.as_deref())
            || is_native(&ty.name)
        {
            continue;
        }
        if is_vk && ctx.video_type_names.contains(&ty.name) {
            continue;
        }

        match ty.category.as_str() {
            "include" | "define" => {}
            "none" => {
                if !is_primitive(&ty.name)
                    && !ty
                        .requires
                        .as_deref()
                        .is_some_and(|r| r.starts_with("vk_video/"))
                {
                    emit_type(
                        out,
                        ctx,
                        &ty.name,
                        &format!("pub type {} = c_void;\n", ty.name),
                    );
                }
            }
            "basetype" => emit_basetype(out, ctx, ty),
            "bitmask" => {
                if let Some(alias) = &ty.alias {
                    emit_type(
                        out,
                        ctx,
                        &ty.name,
                        &format!("pub type {} = {alias};\n", ty.name),
                    );
                } else if is_vk {
                    emit_bitflags_type(out, ctx, registry, ty);
                } else {
                    let base = ty.underlying_type.as_deref().unwrap_or("VkFlags");
                    emit_type(
                        out,
                        ctx,
                        &ty.name,
                        &format!("pub type {} = {};\n", ty.name, rust_base(base)),
                    );
                }
            }
            "handle" => emit_handle(out, ctx, ty),
            "enum" => {
                if is_vk && let Some(flags_type) = ctx.bit_enums_to_flags.get(&ty.name).cloned() {
                    emit_type(
                        out,
                        ctx,
                        &ty.name,
                        &format!("pub type {} = {flags_type};\n", ty.name),
                    );
                } else if let Some(alias) = &ty.alias {
                    emit_type(
                        out,
                        ctx,
                        &ty.name,
                        &format!("pub type {} = {alias};\n", ty.name),
                    );
                } else if ctx.rust_enums.contains_key(&ty.name) {
                    emit_rust_enum(out, ctx, &ty.name);
                } else {
                    let rust_ty = ctx.enum_widths.get(&ty.name).copied().unwrap_or("i32");
                    emit_type(
                        out,
                        ctx,
                        &ty.name,
                        &format!("pub type {} = {rust_ty};\n", ty.name),
                    );
                }
            }
            "struct" | "union" => {
                if let Some(alias) = &ty.alias {
                    emit_type(
                        out,
                        ctx,
                        &ty.name,
                        &format!("pub type {} = {alias};\n", ty.name),
                    );
                }
            }
            "funcpointer" => {}
            other => panic!("unsupported type category {other} for {}", ty.name),
        }
    }
    if out.len()
        == start
            + if is_vk {
                "// Vulkan types\n".len()
            } else {
                "// Video types\n".len()
            }
    {
        out.truncate(start);
    } else {
        out.push('\n');
    }
}

fn emit_rust_enum(out: &mut String, ctx: &mut Context, name: &str) {
    if !ctx.emitted_types.insert(name.to_string()) {
        return;
    }
    let info = ctx
        .rust_enums
        .get(name)
        .unwrap_or_else(|| panic!("unknown Rust enum {name}"));
    emit_cfg(out, ctx.type_condition(name), "");
    out.push_str("#[repr(i32)]\n");
    out.push_str("#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]\n");
    out.push_str(&format!("pub enum {name} {{\n"));
    for variant in &info.variants {
        emit_nested_cfg(out, &variant.condition, ctx.type_condition(name), "    ");
        out.push_str(&format!("    {} = {},\n", variant.name, variant.value));
    }
    out.push_str("}\n");
}

fn emit_basetype(out: &mut String, ctx: &mut Context, ty: &TypeDef) {
    if let Some(alias) = &ty.alias {
        emit_type(
            out,
            ctx,
            &ty.name,
            &format!("pub type {} = {alias};\n", ty.name),
        );
        return;
    }
    if let Some(decl) = &ty.underlying_decl {
        let rust_ty = rust_decl_type(ctx, decl, false);
        emit_type(
            out,
            ctx,
            &ty.name,
            &format!("pub type {} = {rust_ty};\n", ty.name),
        );
    } else if let Some(base) = &ty.underlying_type {
        emit_type(
            out,
            ctx,
            &ty.name,
            &format!("pub type {} = {};\n", ty.name, rust_base(base)),
        );
    } else {
        emit_type(
            out,
            ctx,
            &ty.name,
            &format!("pub type {} = c_void;\n", ty.name),
        );
    }
}

fn emit_bitflags_type(out: &mut String, ctx: &mut Context, registry: &Registry, ty: &TypeDef) {
    let Some(info) = ctx.bitmasks.get(&ty.name).cloned() else {
        let base = ty.underlying_type.as_deref().unwrap_or("VkFlags");
        emit_type(
            out,
            ctx,
            &ty.name,
            &format!("pub type {} = {};\n", ty.name, rust_base(base)),
        );
        return;
    };

    if !ctx.emitted_types.insert(ty.name.clone()) {
        return;
    }

    emit_cfg(out, ctx.type_condition(&ty.name), "");
    out.push_str("crate::bitflags::bitflags! {\n");
    out.push_str("    #[repr(transparent)]\n");
    out.push_str("    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]\n");
    out.push_str(&format!(
        "    pub struct {}: {} {{\n",
        ty.name, info.bits_ty
    ));

    if let Some(bits_name) = &info.bits_name
        && let Some(group) = registry
            .enum_groups
            .iter()
            .find(|group| group.name.as_deref() == Some(bits_name.as_str()))
    {
        for entry in &group.entries {
            if !select::api_matches(entry.api.as_deref()) {
                continue;
            }
            let assoc_name = ctx
                .flag_constants
                .get(&entry.name)
                .map(|constant| constant.assoc_name.as_str())
                .unwrap_or_else(|| panic!("unknown flag constant {}", entry.name));
            let value = bitflag_bits_value(ctx, entry, Some(bits_name), None, Some(&ty.name));
            emit_nested_cfg(
                out,
                ctx.enum_condition(&entry.name),
                ctx.type_condition(&ty.name),
                "        ",
            );
            out.push_str(&format!("        const {assoc_name} = {value};\n"));
        }
    }

    out.push_str("        const _ = !0;\n");
    out.push_str("    }\n");
    out.push_str("}\n");
}

fn emit_handle(out: &mut String, ctx: &mut Context, ty: &TypeDef) {
    if ty
        .handle_macro
        .as_deref()
        .is_some_and(|name| name == "VK_DEFINE_NON_DISPATCHABLE_HANDLE")
    {
        emit_type(
            out,
            ctx,
            &ty.name,
            &format!("pub type {} = u64;\n", ty.name),
        );
    } else {
        let tag = format!("{}_T", ty.name);
        emit_type(
            out,
            ctx,
            &tag,
            &format!("#[repr(C)]\npub struct {tag} {{ _private: [u8; 0] }}\n"),
        );
        emit_type(
            out,
            ctx,
            &ty.name,
            &format!("pub type {} = *mut {tag};\n", ty.name),
        );
    }
}

fn emit_enum_constants(
    out: &mut String,
    ctx: &mut Context,
    enums: &IndexMap<String, ResolvedEnum>,
) {
    let start = out.len();
    section(out, "Constants");
    for required in enums.values() {
        if ctx.flag_constants.contains_key(&required.entry.name) {
            emit_bitflag_extension_entry(
                out,
                ctx,
                &required.entry,
                required.group_name.as_deref(),
                required.extension_number,
            );
        } else {
            emit_enum_entry(
                out,
                ctx,
                &required.entry,
                required.group_name.as_deref(),
                required.extension_number,
            );
        }
    }
    if out.len() == start + "// Constants\n".len() {
        out.truncate(start);
    } else {
        out.push('\n');
    }
}

fn emit_enum_entry(
    out: &mut String,
    ctx: &mut Context,
    entry: &EnumEntry,
    group_name: Option<&str>,
    extension_number: Option<u32>,
) {
    if ctx.emitted_consts.contains(&entry.name) || !select::api_matches(entry.api.as_deref()) {
        return;
    }
    if group_name.is_some_and(|name| ctx.rust_enums.contains_key(name)) {
        return;
    }
    let const_ty = const_type(ctx, entry, group_name);
    let value = const_value(ctx, entry, group_name, extension_number);
    emit_const(out, ctx, &entry.name, &const_ty, &value);
}

fn emit_bitflag_extension_entry(
    out: &mut String,
    ctx: &mut Context,
    entry: &EnumEntry,
    group_name: Option<&str>,
    extension_number: Option<u32>,
) {
    if ctx.bitflag_macro_entries.contains(&entry.name) || !select::api_matches(entry.api.as_deref())
    {
        return;
    }
    let constant = ctx
        .flag_constants
        .get(&entry.name)
        .cloned()
        .unwrap_or_else(|| panic!("unknown flag constant {}", entry.name));
    let key = format!("{}::{}", constant.flags_type, constant.assoc_name);
    if !ctx.emitted_flag_consts.insert(key) {
        return;
    }
    let value = bitflag_bits_value(
        ctx,
        entry,
        group_name,
        extension_number,
        Some(&constant.flags_type),
    );
    emit_cfg(out, ctx.enum_condition(&entry.name), "");
    out.push_str(&format!("impl {} {{\n", constant.flags_type));
    out.push_str(&format!(
        "    pub const {}: Self = Self::from_bits_retain({value});\n",
        constant.assoc_name
    ));
    out.push_str("}\n");
}

fn emit_records(
    out: &mut String,
    ctx: &mut Context,
    registry: &Registry,
    is_vk: bool,
    names: &IndexMap<String, select::FeatureExpr>,
) {
    let start = out.len();
    section(
        out,
        if is_vk {
            "Vulkan records"
        } else {
            "Video records"
        },
    );
    for ty in &registry.types {
        if !names.contains_key(&ty.name)
            || !select::api_matches(ty.api.as_deref())
            || ty.alias.is_some()
        {
            continue;
        }
        if !matches!(ty.category.as_str(), "struct" | "union") {
            continue;
        }
        if is_vk && ctx.video_type_names.contains(&ty.name) {
            continue;
        }
        if ctx.emitted_types.contains(&ty.name) {
            continue;
        }

        if ty.category == "struct" {
            emit_cfg(out, ctx.type_condition(&ty.name), "");
            out.push_str("#[repr(C)]\n#[derive(Copy, Clone)]\n");
            out.push_str(&format!("pub struct {} {{\n", ty.name));
            emit_fields(out, ctx, ty);
            out.push_str("}\n");
        } else {
            emit_cfg(out, ctx.type_condition(&ty.name), "");
            out.push_str("#[repr(C)]\n#[derive(Copy, Clone)]\n");
            out.push_str(&format!("pub union {} {{\n", ty.name));
            emit_fields(out, ctx, ty);
            out.push_str("}\n");
        }
        ctx.emitted_types.insert(ty.name.clone());
    }
    if out.len()
        == start
            + if is_vk {
                "// Vulkan records\n".len()
            } else {
                "// Video records\n".len()
            }
    {
        out.truncate(start);
    } else {
        out.push('\n');
    }
}

fn emit_fields(out: &mut String, ctx: &Context, ty: &TypeDef) {
    let mut bitfield_index = 0usize;
    let mut bitfield_width = 0u32;

    for member in &ty.members {
        if !select::api_matches(member.api.as_deref()) {
            continue;
        }
        if let Some(width) = member.bit_width {
            if bitfield_width + width > 32 {
                bitfield_index += 1;
                out.push_str(&format!("    pub _bitfield_{bitfield_index}: u32,\n"));
                bitfield_width = 0;
            }
            bitfield_width += width;
            continue;
        }

        if bitfield_width > 0 {
            bitfield_index += 1;
            out.push_str(&format!("    pub _bitfield_{bitfield_index}: u32,\n"));
            bitfield_width = 0;
        }

        out.push_str(&format!(
            "    pub {}: {},\n",
            rust_ident(&member.name),
            rust_decl_type(ctx, member, false)
        ));
    }

    if bitfield_width > 0 {
        bitfield_index += 1;
        out.push_str(&format!("    pub _bitfield_{bitfield_index}: u32,\n"));
    }
}

fn emit_func_pointers(
    out: &mut String,
    ctx: &mut Context,
    registry: &Registry,
    names: &IndexMap<String, select::FeatureExpr>,
) {
    let start = out.len();
    section(out, "Callback function pointers");
    for ty in &registry.types {
        if !names.contains_key(&ty.name)
            || ty.category != "funcpointer"
            || !select::api_matches(ty.api.as_deref())
        {
            continue;
        }
        if ty.name == "PFN_vkVoidFunction" {
            emit_type(
                out,
                ctx,
                &ty.name,
                "pub type PFN_vkVoidFunction = Option<unsafe extern \"system\" fn() -> ()>;\n",
            );
            continue;
        }
        let func = ty.func.as_ref().unwrap();
        let ret = rust_decl_type(ctx, &func.proto, true);
        let params = params(ctx, &func.params);
        emit_type(
            out,
            ctx,
            &ty.name,
            &format!(
                "pub type {} = unsafe extern \"system\" fn({params}) -> {ret};\n",
                ty.name
            ),
        );
    }
    if out.len() == start + "// Callback function pointers\n".len() {
        out.truncate(start);
    } else {
        out.push('\n');
    }
}

fn emit_command_pointers(
    out: &mut String,
    ctx: &mut Context,
    vk: &Registry,
    selected_commands: &IndexMap<String, select::FeatureExpr>,
) {
    let start = out.len();
    section(out, "Vulkan command function pointers");
    let commands: IndexMap<_, _> = vk
        .commands
        .iter()
        .map(|command| (command.name.as_str(), command))
        .collect();
    for command in &vk.commands {
        if !selected_commands.contains_key(&command.name)
            || !select::api_matches(command.api.as_deref())
        {
            continue;
        }
        let signature = resolve_command_signature(command, &commands);
        let ret = rust_decl_type(ctx, signature.proto.as_ref().unwrap(), true);
        let params = params(ctx, &signature.params);
        let pfn = format!("PFN_{}", command.name);
        emit_type(
            out,
            ctx,
            &pfn,
            &format!("pub type {pfn} = unsafe extern \"system\" fn({params}) -> {ret};\n"),
        );
    }
    if out.len() == start + "// Vulkan command function pointers\n".len() {
        out.truncate(start);
    } else {
        out.push('\n');
    }
}

fn resolve_command_signature<'a>(
    command: &'a Command,
    commands: &'a IndexMap<&str, &'a Command>,
) -> &'a Command {
    if let Some(alias) = &command.alias {
        commands
            .get(alias.as_str())
            .copied()
            .unwrap_or_else(|| panic!("unknown command alias target {alias}"))
    } else {
        command
    }
}

fn emit_loader_module(out: &mut String, ctx: &Context, vk: &Registry) {
    let selected_commands = selected_command_names(ctx);
    let commands: IndexMap<_, _> = vk
        .commands
        .iter()
        .map(|command| (command.name.as_str(), command))
        .collect();
    let handle_parents = handle_parent_map(vk);
    let dispatchable_handles = dispatchable_handle_names(vk);
    let mut global = Vec::new();
    let mut instance = Vec::new();
    let mut device = Vec::new();

    for command in &vk.commands {
        if !selected_commands.contains(command.name.as_str())
            || !select::api_matches(command.api.as_deref())
        {
            continue;
        }
        match command_scope(command, &commands, &handle_parents, &dispatchable_handles) {
            CommandScope::Global => global.push(command),
            CommandScope::Instance => instance.push(command),
            CommandScope::Device => device.push(command),
        }
    }

    out.push_str("use super::*;\n");
    out.push_str("use core::ffi::CStr;\n\n");
    emit_load_error(out);
    emit_loader_helpers(out);
    emit_loader_struct(
        out,
        ctx,
        &commands,
        "CmdsGlobal",
        CommandScope::Global,
        &global,
    );
    emit_loader_struct(
        out,
        ctx,
        &commands,
        "CmdsInstance",
        CommandScope::Instance,
        &instance,
    );
    emit_loader_struct(
        out,
        ctx,
        &commands,
        "CmdsDevice",
        CommandScope::Device,
        &device,
    );
}

fn emit_load_error(out: &mut String) {
    out.push_str("#[derive(Debug)]\n");
    out.push_str("pub enum LoadError {\n");
    out.push_str("    Symbol {\n");
    out.push_str("        name: &'static CStr,\n");
    out.push_str("        source: libloading::Error,\n");
    out.push_str("    },\n");
    out.push_str("    MissingBootstrap {\n");
    out.push_str("        name: &'static CStr,\n");
    out.push_str("    },\n");
    out.push_str("}\n\n");

    out.push_str("impl core::fmt::Display for LoadError {\n");
    out.push_str(
        "    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {\n",
    );
    out.push_str("        match self {\n");
    out.push_str("            Self::Symbol { name, source } => write!(\n");
    out.push_str("                formatter,\n");
    out.push_str("                \"failed to load Vulkan loader symbol `{}`: {source}\",\n");
    out.push_str("                name.to_str().unwrap_or(\"<invalid symbol>\")\n");
    out.push_str("            ),\n");
    out.push_str("            Self::MissingBootstrap { name } => write!(\n");
    out.push_str("                formatter,\n");
    out.push_str(
        "                \"Vulkan loader did not return required bootstrap symbol `{}`\",\n",
    );
    out.push_str("                name.to_str().unwrap_or(\"<invalid symbol>\")\n");
    out.push_str("            ),\n");
    out.push_str("        }\n");
    out.push_str("    }\n");
    out.push_str("}\n\n");

    out.push_str("impl std::error::Error for LoadError {\n");
    out.push_str("    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {\n");
    out.push_str("        match self {\n");
    out.push_str("            Self::Symbol { source, .. } => Some(source),\n");
    out.push_str("            Self::MissingBootstrap { .. } => None,\n");
    out.push_str("        }\n");
    out.push_str("    }\n");
    out.push_str("}\n\n");
}

fn emit_loader_helpers(out: &mut String) {
    out.push_str("#[cfg(feature = \"core_1_0\")]\n");
    out.push_str("unsafe fn load_get_instance_proc_addr(\n");
    out.push_str("    library: &libloading::Library,\n");
    out.push_str(") -> Result<PFN_vkGetInstanceProcAddr, LoadError> {\n");
    out.push_str(
        "    unsafe { library.get::<PFN_vkGetInstanceProcAddr>(c\"vkGetInstanceProcAddr\") }\n",
    );
    out.push_str("        .map(|symbol| *symbol)\n");
    out.push_str("        .map_err(|source| LoadError::Symbol {\n");
    out.push_str("            name: c\"vkGetInstanceProcAddr\",\n");
    out.push_str("            source,\n");
    out.push_str("        })\n");
    out.push_str("}\n\n");

    out.push_str("#[cfg(feature = \"core_1_0\")]\n");
    out.push_str("unsafe fn load_global_command<T: Copy>(\n");
    out.push_str("    get_instance_proc_addr: PFN_vkGetInstanceProcAddr,\n");
    out.push_str("    name: &'static CStr,\n");
    out.push_str(") -> Option<T> {\n");
    out.push_str("    unsafe { cast_vk_function(get_instance_proc_addr(core::ptr::null_mut(), name.as_ptr())) }\n");
    out.push_str("}\n\n");

    out.push_str("#[cfg(feature = \"core_1_0\")]\n");
    out.push_str("unsafe fn load_instance_command<T: Copy>(\n");
    out.push_str("    get_instance_proc_addr: PFN_vkGetInstanceProcAddr,\n");
    out.push_str("    instance: VkInstance,\n");
    out.push_str("    name: &'static CStr,\n");
    out.push_str(") -> Option<T> {\n");
    out.push_str(
        "    unsafe { cast_vk_function(get_instance_proc_addr(instance, name.as_ptr())) }\n",
    );
    out.push_str("}\n\n");

    out.push_str("#[cfg(feature = \"core_1_0\")]\n");
    out.push_str("unsafe fn load_device_command<T: Copy>(\n");
    out.push_str("    get_device_proc_addr: PFN_vkGetDeviceProcAddr,\n");
    out.push_str("    device: VkDevice,\n");
    out.push_str("    name: &'static CStr,\n");
    out.push_str(") -> Option<T> {\n");
    out.push_str("    unsafe { cast_vk_function(get_device_proc_addr(device, name.as_ptr())) }\n");
    out.push_str("}\n\n");

    out.push_str("#[cfg(feature = \"core_1_0\")]\n");
    out.push_str(
        "unsafe fn cast_vk_function<T: Copy>(function: PFN_vkVoidFunction) -> Option<T> {\n",
    );
    out.push_str("    function.map(|function| {\n");
    out.push_str(
        "        assert_eq!(core::mem::size_of::<T>(), core::mem::size_of_val(&function));\n",
    );
    out.push_str("        unsafe { core::mem::transmute_copy(&function) }\n");
    out.push_str("    })\n");
    out.push_str("}\n\n");
}

fn selected_command_names(ctx: &Context) -> IndexSet<&str> {
    ctx.ownership
        .types
        .keys()
        .filter_map(|name| name.strip_prefix("PFN_"))
        .collect()
}

fn emit_loader_struct(
    out: &mut String,
    ctx: &Context,
    commands: &IndexMap<&str, &Command>,
    struct_name: &str,
    scope: CommandScope,
    struct_commands: &[&Command],
) {
    out.push_str("    #[derive(Clone, Copy, Default)]\n");
    out.push_str(&format!("    pub struct {struct_name} {{\n"));
    for command in struct_commands {
        let pfn = format!("PFN_{}", command.name);
        emit_cfg(out, ctx.type_condition(&pfn), "        ");
        out.push_str(&format!("        pub {}: Option<{pfn}>,\n", command.name));
    }
    out.push_str("    }\n\n");

    out.push_str(&format!("    impl {struct_name} {{\n"));
    emit_loader_load_method(out, ctx, scope, struct_commands);
    for command in struct_commands {
        emit_loader_method(out, ctx, commands, command);
    }
    out.push_str("    }\n\n");
}

fn emit_loader_load_method(
    out: &mut String,
    ctx: &Context,
    scope: CommandScope,
    struct_commands: &[&Command],
) {
    out.push_str("        #[cfg(feature = \"core_1_0\")]\n");
    match scope {
        CommandScope::Global => {
            out.push_str(
                "        pub unsafe fn load(library: &libloading::Library) -> Result<Self, LoadError> {\n",
            );
            out.push_str(
                "            let get_instance_proc_addr = unsafe { load_get_instance_proc_addr(library)? };\n",
            );
            out.push_str("            Ok(Self {\n");
            for command in struct_commands {
                emit_loader_load_field(
                    out,
                    ctx,
                    command,
                    "load_global_command(get_instance_proc_addr, ",
                    ")",
                    Some("get_instance_proc_addr"),
                );
            }
        }
        CommandScope::Instance => {
            out.push_str("        pub unsafe fn load(\n");
            out.push_str("            library: &libloading::Library,\n");
            out.push_str("            instance: VkInstance,\n");
            out.push_str("        ) -> Result<Self, LoadError> {\n");
            out.push_str(
                "            let get_instance_proc_addr = unsafe { load_get_instance_proc_addr(library)? };\n",
            );
            out.push_str("            Ok(Self {\n");
            for command in struct_commands {
                emit_loader_load_field(
                    out,
                    ctx,
                    command,
                    "load_instance_command(get_instance_proc_addr, instance, ",
                    ")",
                    None,
                );
            }
        }
        CommandScope::Device => {
            out.push_str("        pub unsafe fn load(\n");
            out.push_str("            library: &libloading::Library,\n");
            out.push_str("            instance: VkInstance,\n");
            out.push_str("            device: VkDevice,\n");
            out.push_str("        ) -> Result<Self, LoadError> {\n");
            out.push_str(
                "            let get_instance_proc_addr = unsafe { load_get_instance_proc_addr(library)? };\n",
            );
            out.push_str(
                "            let get_device_proc_addr: PFN_vkGetDeviceProcAddr = unsafe {\n",
            );
            out.push_str(
                "                load_instance_command(get_instance_proc_addr, instance, c\"vkGetDeviceProcAddr\")\n",
            );
            out.push_str("            }\n");
            out.push_str("            .ok_or(LoadError::MissingBootstrap {\n");
            out.push_str("                name: c\"vkGetDeviceProcAddr\",\n");
            out.push_str("            })?;\n");
            out.push_str("            Ok(Self {\n");
            for command in struct_commands {
                emit_loader_load_field(
                    out,
                    ctx,
                    command,
                    "load_device_command(get_device_proc_addr, device, ",
                    ")",
                    None,
                );
            }
        }
    }
    out.push_str("            })\n");
    out.push_str("        }\n");
}

fn emit_loader_load_field(
    out: &mut String,
    ctx: &Context,
    command: &Command,
    load_prefix: &str,
    load_suffix: &str,
    direct_value: Option<&str>,
) {
    let pfn = format!("PFN_{}", command.name);
    emit_cfg(out, ctx.type_condition(&pfn), "            ");
    if let Some(value) = direct_value.filter(|_| command.name == "vkGetInstanceProcAddr") {
        out.push_str(&format!("            {}: Some({value}),\n", command.name));
    } else {
        out.push_str(&format!(
            "            {}: unsafe {{ {load_prefix}c\"{}\"{load_suffix} }},\n",
            command.name, command.name
        ));
    }
}

fn emit_loader_method(
    out: &mut String,
    ctx: &Context,
    commands: &IndexMap<&str, &Command>,
    command: &Command,
) {
    let pfn = format!("PFN_{}", command.name);
    let signature = resolve_command_signature(command, commands);
    let ret = rust_decl_type(ctx, signature.proto.as_ref().unwrap(), true);
    let params = params(ctx, &signature.params);
    let args = call_args(&signature.params);

    emit_cfg(out, ctx.type_condition(&pfn), "        ");
    if params.is_empty() {
        out.push_str(&format!(
            "        pub unsafe fn {}(&self) -> {ret} {{\n",
            command.name
        ));
    } else {
        out.push_str(&format!(
            "        pub unsafe fn {}(&self, {params}) -> {ret} {{\n",
            command.name
        ));
    }
    out.push_str(&format!(
        "            unsafe {{ (self.{}.unwrap())({args}) }}\n",
        command.name
    ));
    out.push_str("        }\n");
}

fn command_scope(
    command: &Command,
    commands: &IndexMap<&str, &Command>,
    handle_parents: &IndexMap<String, String>,
    dispatchable_handles: &IndexSet<String>,
) -> CommandScope {
    match command.name.as_str() {
        "vkGetInstanceProcAddr" => return CommandScope::Global,
        "vkGetDeviceProcAddr" => return CommandScope::Instance,
        _ => {}
    }

    let signature = resolve_command_signature(command, commands);
    let Some(first_param) = signature
        .params
        .iter()
        .find(|param| select::api_matches(param.api.as_deref()))
    else {
        return CommandScope::Global;
    };
    let handle = first_param.base.as_str();
    if !dispatchable_handles.contains(handle) {
        return CommandScope::Global;
    }
    command_scope_for_handle(handle, handle_parents)
}

fn command_scope_for_handle(
    handle: &str,
    handle_parents: &IndexMap<String, String>,
) -> CommandScope {
    match handle {
        "VkInstance" | "VkPhysicalDevice" => return CommandScope::Instance,
        "VkDevice" => return CommandScope::Device,
        _ => {}
    }

    let mut current = handle;
    let mut seen = IndexSet::new();
    while let Some(parent) = handle_parents.get(current) {
        if !seen.insert(current.to_string()) {
            break;
        }
        match parent.as_str() {
            "VkDevice" => return CommandScope::Device,
            "VkInstance" | "VkPhysicalDevice" => return CommandScope::Instance,
            _ => current = parent,
        }
    }
    CommandScope::Global
}

fn handle_parent_map(vk: &Registry) -> IndexMap<String, String> {
    vk.types
        .iter()
        .filter(|ty| ty.category == "handle")
        .filter(|ty| select::api_matches(ty.api.as_deref()))
        .filter_map(|ty| {
            ty.parent
                .as_ref()
                .map(|parent| (ty.name.clone(), parent.clone()))
        })
        .collect()
}

fn dispatchable_handle_names(vk: &Registry) -> IndexSet<String> {
    let handle_aliases: IndexMap<_, _> = vk
        .types
        .iter()
        .filter(|ty| ty.category == "handle")
        .filter_map(|ty| {
            ty.alias
                .as_ref()
                .map(|alias| (ty.name.clone(), alias.clone()))
        })
        .collect();
    let mut handles: IndexSet<_> = vk
        .types
        .iter()
        .filter(|ty| ty.category == "handle")
        .filter(|ty| select::api_matches(ty.api.as_deref()))
        .filter(|ty| {
            ty.handle_macro
                .as_deref()
                .is_some_and(|name| name != "VK_DEFINE_NON_DISPATCHABLE_HANDLE")
        })
        .map(|ty| ty.name.clone())
        .collect();

    loop {
        let mut changed = false;
        for (name, alias) in &handle_aliases {
            if !handles.contains(name) && handles.contains(alias) {
                handles.insert(name.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    handles
}

fn params(ctx: &Context, decls: &[Decl]) -> String {
    decls
        .iter()
        .filter(|decl| select::api_matches(decl.api.as_deref()))
        .map(|decl| {
            format!(
                "{}: {}",
                rust_ident(&decl.name),
                rust_decl_type(ctx, decl, false)
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn call_args(decls: &[Decl]) -> String {
    decls
        .iter()
        .filter(|decl| select::api_matches(decl.api.as_deref()))
        .map(|decl| rust_ident(&decl.name))
        .collect::<Vec<_>>()
        .join(", ")
}

fn rust_decl_type(ctx: &Context, decl: &Decl, is_return: bool) -> String {
    let mut ty = if is_return && decl.base == "void" && decl.pointer_const.is_empty() {
        "()".to_string()
    } else {
        rust_base(&decl.base)
    };

    for pointee_const in &decl.pointer_const {
        ty = format!("*{} {ty}", if *pointee_const { "const" } else { "mut" });
    }

    for dim in decl.arrays.iter().rev() {
        ty = format!("[{ty}; {}]", array_dim(dim));
    }

    if !ctx.emitted_types.contains(&decl.base)
        && !is_primitive(&decl.base)
        && !is_native(&decl.base)
    {
        // References to aliases and records can be emitted later. Unknown platform names must be
        // explicit in the native map so accidental by-value ABI guesses do not slip through.
    }

    ty
}

fn rust_base(base: &str) -> String {
    match base {
        "void" => "c_void".to_string(),
        "char" => "c_char".to_string(),
        "float" => "f32".to_string(),
        "double" => "f64".to_string(),
        "int" => "c_int".to_string(),
        "int8_t" => "i8".to_string(),
        "uint8_t" => "u8".to_string(),
        "int16_t" => "i16".to_string(),
        "uint16_t" => "u16".to_string(),
        "int32_t" => "i32".to_string(),
        "uint32_t" => "u32".to_string(),
        "int64_t" => "i64".to_string(),
        "uint64_t" => "u64".to_string(),
        "size_t" => "usize".to_string(),
        other => other.to_string(),
    }
}

fn array_dim(dim: &str) -> String {
    if dim.bytes().all(|b| b.is_ascii_digit()) {
        dim.to_string()
    } else {
        format!("{dim} as usize")
    }
}

fn const_type(ctx: &Context, entry: &EnumEntry, group_name: Option<&str>) -> String {
    if let Some(alias) = &entry.alias
        && let Some(ty) = ctx.const_types.get(alias)
    {
        return ty.clone();
    }
    if entry
        .value
        .as_deref()
        .is_some_and(|value| value.starts_with('"'))
    {
        return "&core::ffi::CStr".to_string();
    }
    if let Some(group_name) = group_name
        && group_name != "API Constants"
    {
        return group_name.to_string();
    }
    if let Some(extends) = &entry.extends {
        return extends.clone();
    }
    if let Some(ty) = &entry.ty {
        return rust_base(ty);
    }
    if let Some(value) = &entry.value {
        if value.contains("ULL") {
            return "u64".to_string();
        }
        if value.contains('.') || value.ends_with('f') || value.ends_with('F') {
            return "f32".to_string();
        }
    }
    if let Some(group_name) = group_name {
        ctx.enum_widths
            .get(group_name)
            .copied()
            .unwrap_or("u32")
            .to_string()
    } else {
        "u32".to_string()
    }
}

fn const_value(
    ctx: &Context,
    entry: &EnumEntry,
    group_name: Option<&str>,
    extension_number: Option<u32>,
) -> String {
    const_value_from_widths(&ctx.enum_widths, entry, group_name, extension_number)
}

fn const_value_from_widths(
    enum_widths: &IndexMap<String, &'static str>,
    entry: &EnumEntry,
    group_name: Option<&str>,
    extension_number: Option<u32>,
) -> String {
    if let Some(bitpos) = entry.bitpos {
        let width = entry
            .extends
            .as_deref()
            .or(group_name)
            .and_then(|name| enum_widths.get(name).copied())
            .unwrap_or("u32");
        return if width == "u64" {
            format!("1u64 << {bitpos}")
        } else {
            format!("1u32 << {bitpos}")
        };
    }
    if let Some(offset) = entry.offset {
        let ext_number = entry
            .extnumber
            .or(extension_number)
            .expect("extension enum offset without extension number");
        let value = 1_000_000_000i64 + (ext_number as i64 - 1) * 1000 + offset as i64;
        return if entry.dir.as_deref() == Some("-") {
            format!("{}", -value)
        } else {
            format!("{value}")
        };
    }
    if let Some(value) = &entry.value {
        return rust_const_expr(value);
    }
    if let Some(alias) = &entry.alias {
        return alias.clone();
    }
    panic!("enum {} has no value, bitpos, offset, or alias", entry.name);
}

fn bitflag_bits_value(
    ctx: &Context,
    entry: &EnumEntry,
    group_name: Option<&str>,
    extension_number: Option<u32>,
    self_flags_type: Option<&str>,
) -> String {
    if let Some(alias) = &entry.alias
        && let Some(alias_constant) = ctx.flag_constants.get(alias)
    {
        return if self_flags_type == Some(alias_constant.flags_type.as_str()) {
            format!("Self::{}.bits()", alias_constant.assoc_name)
        } else {
            format!(
                "{}::{}.bits()",
                alias_constant.flags_type, alias_constant.assoc_name
            )
        };
    }

    const_value(ctx, entry, group_name, extension_number)
}

fn rust_const_expr(value: &str) -> String {
    let value = value.trim();
    if value.starts_with('"') && value.ends_with('"') {
        return format!("c\"{}\"", &value[1..value.len() - 1]);
    }
    if let Some(expr) = match value {
        "(~0U)" => Some("u32::MAX"),
        "(~1U)" => Some("!1u32"),
        "(~2U)" => Some("!2u32"),
        "(~0ULL)" => Some("u64::MAX"),
        _ => None,
    } {
        return expr.to_string();
    }
    if is_float_literal(value) && (value.ends_with('F') || value.ends_with('f')) {
        return format!("{}f32", &value[..value.len() - 1]);
    }
    if let Some(stripped) = value.strip_suffix("ULL") {
        return format!("{stripped}u64");
    }
    if let Some(stripped) = value.strip_suffix('U') {
        return format!("{stripped}u32");
    }
    value.to_string()
}

fn is_float_literal(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    !lower.starts_with("0x") && (value.contains('.') || value.contains('e') || value.contains('E'))
}

fn emit_cfg(out: &mut String, condition: &select::FeatureExpr, indent: &str) {
    assert!(
        !condition.is_false(),
        "attempted to emit item with an impossible feature condition"
    );
    if *condition != select::FeatureExpr::True {
        out.push_str(&format!("{indent}#[cfg({})]\n", condition.cfg_expr()));
    }
}

fn emit_nested_cfg(
    out: &mut String,
    condition: &select::FeatureExpr,
    parent: &select::FeatureExpr,
    indent: &str,
) {
    if !parent.implies(condition) {
        emit_cfg(out, condition, indent);
    }
}

fn emit_const(out: &mut String, ctx: &mut Context, name: &str, ty: &str, value: &str) {
    if ctx.emitted_consts.insert(name.to_string()) {
        ctx.const_types.insert(name.to_string(), ty.to_string());
        emit_cfg(out, ctx.const_condition(name), "");
        out.push_str(&format!("pub const {name}: {ty} = {value};\n"));
    }
}

fn emit_define_fn(out: &mut String, ctx: &mut Context, name: &str, text: &str) {
    if ctx.emitted_consts.insert(name.to_string()) {
        emit_cfg(out, ctx.const_condition(name), "");
        out.push_str(text);
    }
}

fn emit_type(out: &mut String, ctx: &mut Context, name: &str, text: &str) {
    if ctx.emitted_types.insert(name.to_string()) {
        emit_cfg(out, ctx.type_condition(name), "");
        out.push_str(text);
    }
}

fn section(out: &mut String, name: &str) {
    out.push_str(&format!("// {name}\n"));
}

fn find_define_number(registry: &Registry, name: &str) -> String {
    registry
        .types
        .iter()
        .find(|ty| {
            ty.category == "define" && ty.name == name && select::api_matches(ty.api.as_deref())
        })
        .and_then(|ty| ty.define_text.as_deref())
        .and_then(|text| numeric_define_value(text, name))
        .unwrap_or_else(|| panic!("unknown numeric define {name}"))
}

fn numeric_define_value(text: &str, name: &str) -> Option<String> {
    let mut words = text.split_whitespace();
    while let Some(word) = words.next() {
        if word == name {
            let value = words.next()?.trim_end_matches(['u', 'U', 'l', 'L']);
            return (!value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
                .then(|| value.to_string());
        }
    }
    None
}

fn rust_ident(name: &str) -> String {
    match name {
        "type" => "r#type".to_string(),
        _ => name.to_string(),
    }
}

fn is_primitive(name: &str) -> bool {
    matches!(
        name,
        "void"
            | "char"
            | "float"
            | "double"
            | "int"
            | "int8_t"
            | "uint8_t"
            | "int16_t"
            | "uint16_t"
            | "int32_t"
            | "uint32_t"
            | "int64_t"
            | "uint64_t"
            | "size_t"
    )
}

fn native_types() -> &'static [(&'static str, &'static str)] {
    &[
        ("Display", "c_void"),
        ("VisualID", "c_ulong"),
        ("Window", "c_ulong"),
        ("RROutput", "c_ulong"),
        ("wl_display", "c_void"),
        ("wl_surface", "c_void"),
        ("ubm_device", "c_void"),
        ("ubm_surface", "c_void"),
        ("HINSTANCE", "*mut c_void"),
        ("HWND", "*mut c_void"),
        ("HMONITOR", "*mut c_void"),
        ("HANDLE", "*mut c_void"),
        ("SECURITY_ATTRIBUTES", "c_void"),
        ("DWORD", "u32"),
        ("LPCWSTR", "*const u16"),
        ("xcb_connection_t", "c_void"),
        ("xcb_visualid_t", "u32"),
        ("xcb_window_t", "u32"),
        ("IDirectFB", "c_void"),
        ("IDirectFBSurface", "c_void"),
        ("zx_handle_t", "u32"),
        ("GgpStreamDescriptor", "i32"),
        ("GgpFrameToken", "i32"),
        ("_screen_context", "c_void"),
        ("_screen_window", "c_void"),
        ("_screen_buffer", "c_void"),
        ("NvSciSyncAttrList", "*mut c_void"),
        ("NvSciSyncObj", "*mut c_void"),
        ("NvSciSyncFence", "c_void"),
        ("NvSciBufAttrList", "*mut c_void"),
        ("NvSciBufObj", "*mut c_void"),
        ("ANativeWindow", "c_void"),
        ("AHardwareBuffer", "c_void"),
        ("CAMetalLayer", "c_void"),
        ("MTLDevice_id", "*mut c_void"),
        ("MTLCommandQueue_id", "*mut c_void"),
        ("MTLBuffer_id", "*mut c_void"),
        ("MTLTexture_id", "*mut c_void"),
        ("MTLSharedEvent_id", "*mut c_void"),
        ("IOSurfaceRef", "*mut c_void"),
        ("OHNativeWindow", "c_void"),
        ("OHBufferHandle", "c_void"),
        ("OH_NativeBuffer", "c_void"),
    ]
}

fn is_native(name: &str) -> bool {
    native_types().iter().any(|(native, _)| *native == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn propagates_promoted_and_conditional_ownership() {
        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let vk = Registry::load(manifest_dir.join("../spec/vk.xml").to_str().unwrap());
        let video = Registry::load(manifest_dir.join("../spec/video.xml").to_str().unwrap());
        let selection = select::select_vulkan(&vk, &video);
        let enum_index = enum_index(&vk, &video, &selection);
        let mut modules = emit_modules(&selection, &enum_index);
        expand_module_dependencies(&vk, &video, &enum_index, &mut modules);
        let ctx = Context::new(&vk, &video, &modules);

        let maintenance5 = select::FeatureExpr::feature("vk_khr_maintenance5");
        assert!(maintenance5.implies(ctx.type_condition("VkPipelineCreateFlags2")));
        assert!(maintenance5.implies(ctx.type_condition("VkPipelineCreateFlags2CreateInfo")));

        let maintenance11_with_extended_flags = select::FeatureExpr::all([
            select::FeatureExpr::feature("vk_khr_maintenance11"),
            select::FeatureExpr::feature("vk_khr_extended_flags"),
        ]);
        let image_flag =
            ctx.enum_condition("VK_IMAGE_CREATE_2_ALIAS_SINGLE_LAYER_DESCRIPTOR_BIT_KHR");
        assert!(maintenance11_with_extended_flags.implies(image_flag));
        assert!(
            !maintenance11_with_extended_flags
                .implies(ctx.enum_condition("VK_SHADER_CREATE_INDEPENDENT_SETS_BIT_KHR"))
        );
    }

    #[test]
    fn translates_c_constants() {
        assert_eq!(rust_const_expr("(~0U)"), "u32::MAX");
        assert_eq!(rust_const_expr("1000.0F"), "1000.0f32");
        assert_eq!(rust_const_expr("0x7FFFFFFF"), "0x7FFFFFFF");
        assert_eq!(rust_const_expr("0xFF"), "0xFF");
        assert_eq!(rust_const_expr("\"VK_EXT_test\""), "c\"VK_EXT_test\"");
    }

    #[test]
    fn parses_numeric_define_values() {
        assert_eq!(
            numeric_define_value("#define VK_HEADER_VERSION 349", "VK_HEADER_VERSION"),
            Some("349".to_string())
        );
        assert_eq!(
            numeric_define_value("#define EXAMPLE 123U", "EXAMPLE"),
            Some("123".to_string())
        );
        assert_eq!(
            numeric_define_value("#define EXAMPLE SOME_MACRO(1)", "EXAMPLE"),
            None
        );
    }

    #[test]
    fn derives_bitflag_associated_names() {
        assert_eq!(
            flag_assoc_name("VkQueueFlagBits", "VK_QUEUE_GRAPHICS_BIT"),
            "GRAPHICS"
        );
        assert_eq!(
            flag_assoc_name(
                "VkPipelineStageFlagBits2",
                "VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT_KHR"
            ),
            "ALL_TRANSFER_KHR"
        );
        assert_eq!(
            flag_assoc_name(
                "VkTensorCreateFlagBitsARM",
                "VK_TENSOR_CREATE_MUTABLE_FORMAT_BIT_ARM"
            ),
            "MUTABLE_FORMAT_ARM"
        );
    }

    #[test]
    fn derives_rust_enum_variant_names() {
        assert_eq!(
            enum_variant_name("VkStructureType", "VK_STRUCTURE_TYPE_APPLICATION_INFO"),
            "ApplicationInfo"
        );
        assert_eq!(
            enum_variant_name(
                "VkStructureType",
                "VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR"
            ),
            "SwapchainCreateInfoKhr"
        );
        assert_eq!(enum_variant_name("VkResult", "VK_SUCCESS"), "Success");
        assert_eq!(
            enum_variant_name("VkResult", "VK_ERROR_OUT_OF_HOST_MEMORY"),
            "ErrorOutOfHostMemory"
        );
        assert_eq!(
            enum_variant_name("VkPresentModeKHR", "VK_PRESENT_MODE_FIFO_RELAXED_KHR"),
            "FifoRelaxed"
        );
        assert_eq!(
            enum_variant_name(
                "StdVideoH264ProfileIdc",
                "STD_VIDEO_H264_PROFILE_IDC_BASELINE"
            ),
            "Baseline"
        );
    }

    #[test]
    fn omits_rust_enum_alias_variants() {
        let mut infos = IndexMap::new();
        let mut seen_entries = IndexMap::new();
        let mut seen_variants = IndexMap::new();
        let mut seen_values = IndexMap::new();
        let mut enum_widths = IndexMap::new();
        enum_widths.insert("VkResult".to_string(), "i32");
        let condition = select::FeatureExpr::feature("core_1_0");

        insert_rust_enum_variant(
            &mut infos,
            &mut seen_entries,
            &mut seen_variants,
            &mut seen_values,
            &enum_widths,
            "VkResult",
            &enum_entry("VK_SUCCESS", Some("0"), None),
            None,
            &condition,
        );
        insert_rust_enum_variant(
            &mut infos,
            &mut seen_entries,
            &mut seen_variants,
            &mut seen_values,
            &enum_widths,
            "VkResult",
            &enum_entry("VK_SUCCESS_ALIAS", None, Some("VK_SUCCESS")),
            None,
            &condition,
        );

        let variants = &infos.get("VkResult").unwrap().variants;
        assert_eq!(variants.len(), 1);
        assert_eq!(variants[0].name, "Success");
    }

    #[test]
    fn selects_bitmask_storage_width() {
        assert_eq!(bitmask_bits_ty(Some("VkFlags")), "u32");
        assert_eq!(bitmask_bits_ty(Some("VkFlags64")), "u64");
        assert_eq!(bitmask_bits_ty(None), "u32");
    }

    #[test]
    fn classifies_command_scopes() {
        let commands = vec![
            command("vkCreateInstance", &[]),
            command("vkGetInstanceProcAddr", &[("instance", "VkInstance")]),
            command("vkGetDeviceProcAddr", &[("device", "VkDevice")]),
            command(
                "vkGetPhysicalDeviceProperties",
                &[("physicalDevice", "VkPhysicalDevice")],
            ),
            command("vkQueueSubmit", &[("queue", "VkQueue")]),
            command("vkCmdDraw", &[("commandBuffer", "VkCommandBuffer")]),
        ];
        let command_map: IndexMap<_, _> = commands
            .iter()
            .map(|command| (command.name.as_str(), command))
            .collect();
        let handle_parents = IndexMap::from([
            ("VkPhysicalDevice".to_string(), "VkInstance".to_string()),
            ("VkDevice".to_string(), "VkPhysicalDevice".to_string()),
            ("VkQueue".to_string(), "VkDevice".to_string()),
            ("VkCommandBuffer".to_string(), "VkCommandPool".to_string()),
            ("VkCommandPool".to_string(), "VkDevice".to_string()),
        ]);
        let dispatchable_handles = IndexSet::from([
            "VkInstance".to_string(),
            "VkPhysicalDevice".to_string(),
            "VkDevice".to_string(),
            "VkQueue".to_string(),
            "VkCommandBuffer".to_string(),
        ]);

        let scope = |name| {
            command_scope(
                command_map.get(name).copied().unwrap(),
                &command_map,
                &handle_parents,
                &dispatchable_handles,
            )
        };

        assert_eq!(scope("vkCreateInstance"), CommandScope::Global);
        assert_eq!(scope("vkGetInstanceProcAddr"), CommandScope::Global);
        assert_eq!(scope("vkGetDeviceProcAddr"), CommandScope::Instance);
        assert_eq!(
            scope("vkGetPhysicalDeviceProperties"),
            CommandScope::Instance
        );
        assert_eq!(scope("vkQueueSubmit"), CommandScope::Device);
        assert_eq!(scope("vkCmdDraw"), CommandScope::Device);
    }

    #[test]
    fn renders_loader_call_arguments() {
        let decls = vec![
            decl("commandBuffer", "VkCommandBuffer"),
            decl("type", "VkImageType"),
        ];
        assert_eq!(call_args(&decls), "commandBuffer, r#type");
    }

    fn enum_entry(name: &str, value: Option<&str>, alias: Option<&str>) -> EnumEntry {
        EnumEntry {
            name: name.to_string(),
            value: value.map(ToOwned::to_owned),
            bitpos: None,
            offset: None,
            alias: alias.map(ToOwned::to_owned),
            extends: None,
            extnumber: None,
            dir: None,
            ty: None,
            api: None,
        }
    }

    fn command(name: &str, params: &[(&str, &str)]) -> Command {
        Command {
            name: name.to_string(),
            api: None,
            alias: None,
            proto: Some(decl(name, "void")),
            params: params.iter().map(|(name, base)| decl(name, base)).collect(),
        }
    }

    fn decl(name: &str, base: &str) -> Decl {
        Decl {
            name: name.to_string(),
            api: None,
            base: base.to_string(),
            base_const: false,
            pointer_const: Vec::new(),
            arrays: Vec::new(),
            bit_width: None,
        }
    }
}
