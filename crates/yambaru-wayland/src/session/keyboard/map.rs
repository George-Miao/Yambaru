use std::collections::BTreeSet;
use std::{env, fs, io};

use smithay::input::keyboard::xkb;

use super::{Profile, invalid};

pub(super) fn compile(profile: &Profile) -> io::Result<(String, xkb::Keymap)> {
    if profile.layouts.len() > 4
        || (!profile.variants.is_empty() && profile.variants.len() != profile.layouts.len())
    {
        return Err(invalid(
            "expected up to four layouts with aligned XKB variants",
        ));
    }
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let rules = profile.rules.as_deref().unwrap_or("");
    let model = profile.model.as_deref().unwrap_or("");
    if profile.rules.is_some()
        || profile.model.is_some()
        || !profile.layouts.is_empty()
        || !profile.options.is_empty()
    {
        check_names(&context, profile)?;
    }
    let map = xkb::Keymap::new_from_names(
        &context,
        rules,
        model,
        &profile.layouts.join(","),
        &profile.variants.join(","),
        (!profile.options.is_empty()).then(|| profile.options.join(",")),
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .ok_or_else(|| invalid("cannot compile XKB profile"))?;
    let text = map.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
    let parsed = xkb::Keymap::new_from_string(
        &context,
        text.clone(),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .ok_or_else(|| invalid("cannot load serialized XKB profile"))?;
    if !profile.layouts.is_empty() && parsed.num_layouts() as usize != profile.layouts.len() {
        return Err(invalid("XKB did not apply all requested layouts"));
    }
    Ok((text, parsed))
}

pub(super) fn names(map: &xkb::Keymap) -> io::Result<Vec<String>> {
    if !(1..=4).contains(&map.num_layouts()) {
        return Err(invalid("XKB requires one to four groups"));
    }
    (0..map.num_layouts())
        .map(|group| {
            let name = map.layout_get_name(group);
            if !(1..=255).contains(&name.len()) {
                return Err(invalid("XKB group name must contain 1 to 255 bytes"));
            }
            Ok(name.to_owned())
        })
        .collect()
}

// libxkbcommon accepts unknown models and options by ignoring them. Consult the
// selected rules' registry, not merely the success of the compiler. Treat every
// name as one token, never an include expression, path or RMLVO list.
fn check_names(context: &xkb::Context, profile: &Profile) -> io::Result<()> {
    let default_rules = env::var("XKB_DEFAULT_RULES").ok().filter(|s| !s.is_empty());
    let rules = profile
        .rules
        .as_deref()
        .or(default_rules.as_deref())
        .unwrap_or("evdev");
    if !token(rules) {
        return Err(invalid("invalid XKB rules name"));
    }
    let path = context
        .include_paths()
        .map(|root| root.join("rules").join(rules))
        .find(|path| path.is_file())
        .ok_or_else(|| invalid("unknown XKB rules"))?;
    let registry = fs::read_to_string(path.with_extension("lst"))?;
    let mut section = "";
    let mut entries = BTreeSet::new();
    for line in registry.lines() {
        let mut words = line.split_whitespace();
        match words.next() {
            Some("!") => section = words.next().unwrap_or(""),
            Some(name) => {
                let layout = if section == "variant" {
                    words.next().unwrap_or("").trim_end_matches(':')
                } else {
                    ""
                };
                entries.insert((section, name, layout));
            }
            None => {}
        }
    }
    if let Some(model) = profile.model.as_deref()
        && (!token(model) || !entries.contains(&("model", model, "")))
    {
        return Err(invalid("unknown XKB model"));
    }
    for (index, layout) in profile.layouts.iter().enumerate() {
        if !token(layout) || !entries.contains(&("layout", layout, "")) {
            return Err(invalid("unknown XKB layout"));
        }
        if let Some(variant) = profile.variants.get(index)
            && !variant.is_empty()
            && (!token(variant) || !entries.contains(&("variant", variant, layout)))
        {
            return Err(invalid("unknown XKB layout variant"));
        }
    }
    let mut options = BTreeSet::new();
    for option in &profile.options {
        if !option.contains(':')
            || !option.split(':').all(token)
            || !entries.contains(&("option", option, ""))
            || !options.insert(option)
        {
            return Err(invalid("unknown or duplicate XKB option"));
        }
    }
    Ok(())
}

fn token(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}
