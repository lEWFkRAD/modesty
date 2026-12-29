//! The line icons a widget can use: Lucide (ISC), one per line as `name<TAB>shapes`, sorted.

use std::collections::HashMap;
use std::sync::LazyLock;

static ICONS: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
    include_str!("../../assets/widgets/icons.txt")
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .collect()
});

/// The shapes of an icon, in a box of 24. For a name that does not exist, the one that comes
/// closest: `water-droplet` gives `droplet`.
pub(super) fn shapes(name: &str) -> Option<&'static str> {
    let name = name.trim().replace([' ', '_'], "-");
    if let Some(found) = ICONS.get(name.as_str()) {
        return Some(found);
    }
    let known = match name.as_str() {
        "fire" => "flame",
        "water" => "droplet",
        "home" => "house",
        "edit" => "pencil",
        "tooth" | "toothbrush" => "sparkles",
        "running" | "run" | "walk" => "footprints",
        "money" => "banknote",
        "workout" | "gym" | "exercise" | "pushups" => "dumbbell",
        _ => "",
    };
    ICONS.get(known).copied().or_else(|| {
        name.split('-')
            .rev()
            .find_map(|word| ICONS.get(word).copied())
    })
}
