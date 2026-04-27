use crate::registry::{EnumEntry, Registry};
use indexmap::IndexSet;

#[derive(Debug, Clone)]
pub struct RequiredEnum {
    pub entry: EnumEntry,
    pub extension_number: Option<u32>,
}

#[derive(Debug)]
pub struct Selection {
    pub modules: Vec<SelectedModule>,
}

#[derive(Debug, Clone)]
pub struct SelectedModule {
    pub source_name: String,
    pub rust_name: String,
    pub guards: IndexSet<String>,
    pub types: IndexSet<String>,
    pub commands: IndexSet<String>,
    pub enums: Vec<RequiredEnum>,
}

pub fn select_vulkan(vk: &Registry, video: &Registry) -> Selection {
    let mut symbols = IndexSet::new();
    for feature in &vk.features {
        if api_matches(Some(&feature.api)) {
            symbols.insert(feature.name.clone());
        }
    }
    for extension in &vk.extensions {
        if supported_vulkan(&extension.supported) {
            symbols.insert(extension.name.clone());
        }
    }
    for extension in &video.extensions {
        if supported_vulkan(&extension.supported) {
            symbols.insert(extension.name.clone());
        }
    }

    let mut modules = Vec::new();

    for feature in &vk.features {
        if !api_matches(Some(&feature.api))
            || !depends_matches(feature.depends.as_deref(), &symbols)
        {
            continue;
        }
        let module_idx = core_module_for_feature(&feature.name)
            .map(|rust_name| ensure_module(&mut modules, &feature.name, rust_name));
        if feature.apitype.as_deref() != Some("internal")
            && let Some(module_idx) = module_idx
        {
            modules[module_idx].guards.insert(feature.name.clone());
        }
        for require in &feature.requires {
            if !depends_matches(require.depends.as_deref(), &symbols) {
                continue;
            }
            if let Some(module_idx) = module_idx {
                add_require(&mut modules[module_idx], require, None);
            }
        }
    }

    for extension in &vk.extensions {
        if !supported_vulkan(&extension.supported)
            || !depends_matches(extension.depends.as_deref(), &symbols)
        {
            continue;
        }
        let rust_name = module_name(&extension.name);
        let module_idx = ensure_module(&mut modules, &extension.name, &rust_name);
        modules[module_idx].guards.insert(extension.name.clone());
        for require in &extension.requires {
            if !api_matches(require.api.as_deref())
                || !depends_matches(require.depends.as_deref(), &symbols)
            {
                continue;
            }
            add_require(&mut modules[module_idx], require, Some(extension.number));
        }
    }

    for extension in &video.extensions {
        if !supported_vulkan(&extension.supported) {
            continue;
        }
        let rust_name = module_name(&extension.name);
        let module_idx = ensure_module(&mut modules, &extension.name, &rust_name);
        modules[module_idx].guards.insert(extension.name.clone());
        for require in &extension.requires {
            add_require(&mut modules[module_idx], require, Some(extension.number));
        }
    }

    Selection { modules }
}

pub fn feature_names(vk: &Registry, video: &Registry) -> Vec<String> {
    select_vulkan(vk, video)
        .modules
        .into_iter()
        .map(|module| module.rust_name)
        .collect()
}

pub fn api_matches(api: Option<&str>) -> bool {
    api.map(|api| {
        api.split(',')
            .any(|part| matches!(part.trim(), "vulkan" | "vulkanbase"))
    })
    .unwrap_or(true)
}

fn supported_vulkan(supported: &str) -> bool {
    supported
        .split(',')
        .any(|part| matches!(part.trim(), "vulkan" | "vulkanbase"))
}

pub fn module_name(source: &str) -> String {
    source.to_ascii_lowercase()
}

fn core_module_for_feature(name: &str) -> Option<&'static str> {
    match name {
        "VK_BASE_VERSION_1_0"
        | "VK_COMPUTE_VERSION_1_0"
        | "VK_GRAPHICS_VERSION_1_0"
        | "VK_VERSION_1_0" => Some("core_1_0"),
        "VK_BASE_VERSION_1_1"
        | "VK_COMPUTE_VERSION_1_1"
        | "VK_GRAPHICS_VERSION_1_1"
        | "VK_VERSION_1_1" => Some("core_1_1"),
        "VK_BASE_VERSION_1_2"
        | "VK_COMPUTE_VERSION_1_2"
        | "VK_GRAPHICS_VERSION_1_2"
        | "VK_VERSION_1_2" => Some("core_1_2"),
        "VK_BASE_VERSION_1_3"
        | "VK_COMPUTE_VERSION_1_3"
        | "VK_GRAPHICS_VERSION_1_3"
        | "VK_VERSION_1_3" => Some("core_1_3"),
        "VK_BASE_VERSION_1_4"
        | "VK_COMPUTE_VERSION_1_4"
        | "VK_GRAPHICS_VERSION_1_4"
        | "VK_VERSION_1_4" => Some("core_1_4"),
        _ => None,
    }
}

fn ensure_module(modules: &mut Vec<SelectedModule>, source_name: &str, rust_name: &str) -> usize {
    if let Some((idx, _)) = modules
        .iter()
        .enumerate()
        .find(|(_, module)| module.rust_name == rust_name)
    {
        return idx;
    }

    modules.push(SelectedModule {
        source_name: source_name.to_string(),
        rust_name: rust_name.to_string(),
        guards: IndexSet::new(),
        types: IndexSet::new(),
        commands: IndexSet::new(),
        enums: Vec::new(),
    });
    modules.len() - 1
}

fn add_require(
    module: &mut SelectedModule,
    require: &crate::registry::Require,
    extension_number: Option<u32>,
) {
    module.types.extend(require._types.iter().cloned());
    module.commands.extend(require.commands.iter().cloned());
    module
        .enums
        .extend(require.enums.iter().cloned().map(|entry| RequiredEnum {
            entry,
            extension_number,
        }));
}

fn depends_matches(depends: Option<&str>, symbols: &IndexSet<String>) -> bool {
    depends
        .map(|depends| Parser::new(depends, symbols).parse())
        .unwrap_or(true)
}

struct Parser<'a> {
    input: &'a [u8],
    pos: usize,
    symbols: &'a IndexSet<String>,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str, symbols: &'a IndexSet<String>) -> Self {
        Self {
            input: input.as_bytes(),
            pos: 0,
            symbols,
        }
    }

    fn parse(mut self) -> bool {
        let value = self.expr();
        self.skip_ws();
        value
    }

    fn expr(&mut self) -> bool {
        let mut value = self.term();
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'+') => {
                    self.pos += 1;
                    value = value && self.term();
                }
                Some(b',') => {
                    self.pos += 1;
                    value = value || self.term();
                }
                _ => return value,
            }
        }
    }

    fn term(&mut self) -> bool {
        self.skip_ws();
        match self.peek() {
            Some(b'(') => {
                self.pos += 1;
                let value = self.expr();
                self.skip_ws();
                if self.peek() == Some(b')') {
                    self.pos += 1;
                }
                value
            }
            Some(b'!') => {
                self.pos += 1;
                !self.term()
            }
            _ => {
                let token = self.token().to_string();
                token.contains("::") || self.symbols.contains(&token)
            }
        }
    }

    fn token(&mut self) -> &str {
        self.skip_ws();
        let start = self.pos;
        while let Some(ch) = self.peek() {
            if ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b':') {
                self.pos += 1;
            } else {
                break;
            }
        }
        std::str::from_utf8(&self.input[start..self.pos]).unwrap()
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(|ch| ch.is_ascii_whitespace()) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.input.get(self.pos).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_depends_left_to_right() {
        let mut symbols = IndexSet::new();
        symbols.insert("A".to_string());
        symbols.insert("C".to_string());
        assert!(depends_matches(Some("A+B,C"), &symbols));
        assert!(!depends_matches(Some("A+(B,C)+D"), &symbols));
        assert!(depends_matches(Some("A+VkFoo::bar"), &symbols));
    }

    #[test]
    fn derives_module_names() {
        assert_eq!(module_name("VK_KHR_surface"), "vk_khr_surface");
        assert_eq!(
            module_name("vulkan_video_codec_h264std_decode"),
            "vulkan_video_codec_h264std_decode"
        );
    }
}
