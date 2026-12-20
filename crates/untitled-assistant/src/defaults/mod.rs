// Installation manifest only. The runtime catalog always comes from the Ed directory.
pub const FILES: &[(&str, &str)] = &[
    ("ED.md", include_str!("ED.md")),
    ("skills/consistency/SKILL.md", include_str!("consistency/SKILL.md")),
    ("skills/help/SKILL.md", include_str!("help/SKILL.md")),
    ("skills/logic/SKILL.md", include_str!("logic/SKILL.md")),
    ("skills/tighten/SKILL.md", include_str!("tighten/SKILL.md")),
    ("skills/translate/SKILL.md", include_str!("translate/SKILL.md")),
    ("skills/verify/SKILL.md", include_str!("verify/SKILL.md")),
    ("skills/yomiyasu/SKILL.md", include_str!("yomiyasu/SKILL.md")),
    ("skills/yomiyasu/LICENSE", include_str!("yomiyasu/LICENSE")),
];
