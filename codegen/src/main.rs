mod ctype;
mod emit;
mod registry;
mod select;

fn main() {
    let vk = registry::Registry::load("spec/vk.xml");
    let video = registry::Registry::load("spec/video.xml");
    let generated = emit::generate(&vk, &video);
    let features = select::feature_names(&vk, &video);

    let old_file = std::path::Path::new("volcanic/src/generated.rs");
    if old_file.exists() {
        std::fs::remove_file(old_file).unwrap();
    }

    let out_dir = std::path::Path::new("volcanic/src/generated");
    if out_dir.exists() {
        std::fs::remove_dir_all(out_dir).unwrap();
    }

    let out_file = std::path::Path::new("volcanic/src/lib.rs");
    let loader_file = std::path::Path::new("volcanic/src/loader.rs");
    std::fs::write(out_file, generated.lib_rs).unwrap();
    std::fs::write(loader_file, generated.loader_rs).unwrap();
    write_crate_features(std::path::Path::new("volcanic/Cargo.toml"), &features);

    let status = std::process::Command::new("rustfmt")
        .arg("--edition")
        .arg("2024")
        .arg(out_file)
        .arg(loader_file)
        .status()
        .expect("failed to run rustfmt");
    assert!(status.success(), "rustfmt failed");
}

fn write_crate_features(manifest_path: &std::path::Path, features: &[String]) {
    let manifest = std::fs::read_to_string(manifest_path).unwrap();
    let feature_section = feature_section(features);
    let lines: Vec<_> = manifest.lines().collect();

    let Some(start) = lines.iter().position(|line| line.trim() == "[features]") else {
        let separator = if manifest.ends_with('\n') {
            "\n"
        } else {
            "\n\n"
        };
        std::fs::write(
            manifest_path,
            format!("{manifest}{separator}{feature_section}"),
        )
        .unwrap();
        return;
    };

    let end = lines
        .iter()
        .enumerate()
        .skip(start + 1)
        .find_map(|(idx, line)| {
            let trimmed = line.trim();
            (trimmed.starts_with('[') && trimmed.ends_with(']')).then_some(idx)
        })
        .unwrap_or(lines.len());

    let mut updated = String::new();
    let prefix_end = lines[..start]
        .iter()
        .rposition(|line| !line.trim().is_empty())
        .map(|idx| idx + 1)
        .unwrap_or(0);
    if prefix_end > 0 {
        updated.push_str(&lines[..prefix_end].join("\n"));
        updated.push_str("\n\n");
    }
    updated.push_str(&feature_section);
    if end < lines.len() {
        updated.push('\n');
        updated.push_str(&lines[end..].join("\n"));
        updated.push('\n');
    }
    std::fs::write(manifest_path, updated).unwrap();
}

fn feature_section(features: &[String]) -> String {
    let mut out = String::new();
    out.push_str("[features]\n");
    out.push_str("default = []\n");
    out.push_str("everything = [\n");
    for feature in features {
        out.push_str(&format!("    \"{feature}\",\n"));
    }
    out.push_str("]\n\n");
    out.push_str("loader = [\"dep:libloading\"]\n");
    for feature in features {
        let dependencies = feature_dependencies(feature);
        if dependencies.is_empty() {
            out.push_str(&format!("{feature} = []\n"));
        } else {
            out.push_str(&format!("{feature} = ["));
            for (idx, dependency) in dependencies.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                out.push_str(&format!("\"{dependency}\""));
            }
            out.push_str("]\n");
        }
    }
    out
}

fn feature_dependencies(feature: &str) -> &'static [&'static str] {
    match feature {
        "core_1_1" => &["core_1_0"],
        "core_1_2" => &["core_1_1"],
        "core_1_3" => &["core_1_2"],
        "core_1_4" => &["core_1_3"],
        _ => &[],
    }
}
