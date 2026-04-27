#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decl {
    pub name: String,
    pub api: Option<String>,
    pub base: String,
    pub base_const: bool,
    pub pointer_const: Vec<bool>,
    pub arrays: Vec<String>,
    pub bit_width: Option<u32>,
}

pub fn parse_decl(node: roxmltree::Node<'_, '_>) -> Decl {
    let mut before_type = String::new();
    let mut after_type = String::new();
    let mut after_name = String::new();
    let mut base = None;
    let mut name = None;
    let mut state = State::BeforeType;

    for child in node.children() {
        if child.is_text() {
            match state {
                State::BeforeType => before_type.push_str(child.text().unwrap()),
                State::AfterType => after_type.push_str(child.text().unwrap()),
                State::AfterName => after_name.push_str(child.text().unwrap()),
            }
        } else if child.has_tag_name("type") {
            base = Some(child.text().unwrap().trim().to_string());
            state = State::AfterType;
        } else if child.has_tag_name("name") {
            name = Some(child.text().unwrap().trim().to_string());
            state = State::AfterName;
        } else if child.has_tag_name("enum") {
            if state == State::AfterName {
                after_name.push_str(child.text().unwrap_or(""));
            }
        } else if !child.has_tag_name("comment") {
            match state {
                State::BeforeType => before_type.push_str(child.text().unwrap_or("")),
                State::AfterType => after_type.push_str(child.text().unwrap_or("")),
                State::AfterName => after_name.push_str(child.text().unwrap_or("")),
            }
        }
    }

    let base = base.expect("declaration without <type>");
    let name = name.expect("declaration without <name>");
    let base_const = before_type.split_whitespace().any(|part| part == "const");
    let pointer_const = pointer_levels(base_const, &after_type);
    let arrays = parse_arrays(&after_name);
    let bit_width = parse_bit_width(&after_name);

    Decl {
        name,
        api: node.attribute("api").map(ToOwned::to_owned),
        base,
        base_const,
        pointer_const,
        arrays,
        bit_width,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    BeforeType,
    AfterType,
    AfterName,
}

fn pointer_levels(base_const: bool, after_type: &str) -> Vec<bool> {
    let chars: Vec<char> = after_type.chars().collect();
    let mut star_positions = Vec::new();
    for (i, ch) in chars.iter().enumerate() {
        if *ch == '*' {
            star_positions.push(i);
        }
    }
    if star_positions.is_empty() {
        return Vec::new();
    }

    let mut const_after_star = Vec::new();
    for (idx, pos) in star_positions.iter().enumerate() {
        let end = star_positions.get(idx + 1).copied().unwrap_or(chars.len());
        let segment: String = chars[pos + 1..end].iter().collect();
        const_after_star.push(segment.split_whitespace().any(|part| part == "const"));
    }

    let mut levels = Vec::new();
    for idx in 0..star_positions.len() {
        let pointee_const = if idx == 0 {
            base_const
        } else {
            const_after_star[idx - 1]
        };
        levels.push(pointee_const);
    }
    levels
}

fn parse_arrays(after_name: &str) -> Vec<String> {
    let mut arrays = Vec::new();
    let bytes = after_name.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end] != b']' {
                end += 1;
            }
            arrays.push(after_name[start..end].trim().to_string());
            i = end;
        }
        i += 1;
    }
    arrays
}

fn parse_bit_width(after_name: &str) -> Option<u32> {
    let (_, rhs) = after_name.split_once(':')?;
    rhs.split_whitespace().next().unwrap().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decl(xml: &str) -> Decl {
        let doc = roxmltree::Document::parse(xml).unwrap();
        parse_decl(doc.root_element())
    }

    #[test]
    fn parses_const_pointer_to_const_pointer() {
        let d = decl("<param>const <type>char</type>* const* <name>names</name></param>");
        assert_eq!(d.base, "char");
        assert_eq!(d.pointer_const, vec![true, true]);
    }

    #[test]
    fn parses_arrays_and_bitfields() {
        let d = decl(
            "<member><type>uint8_t</type> <name>uuid</name>[<enum>VK_UUID_SIZE</enum>]</member>",
        );
        assert_eq!(d.arrays, vec!["VK_UUID_SIZE"]);

        let d = decl("<member><type>uint32_t</type> <name>flag</name> : 1</member>");
        assert_eq!(d.bit_width, Some(1));
    }
}
