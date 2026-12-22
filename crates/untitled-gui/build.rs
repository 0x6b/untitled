use std::{
    env::var_os,
    fs::{read, write},
};

#[cfg(windows)]
use embed_resource::NONE;
#[cfg(windows)]
use embed_resource::compile;
use ttf_parser::{Face, cmap::Subtable};

fn main() {
    use std::{collections::BTreeSet, path::Path};

    use unicode_width::UnicodeWidthChar;

    println!("cargo:rustc-check-cfg=cfg(untitled_pgo_train)");
    let path = "../../assets/fonts/WarpnineMono-Regular.ttf";
    println!("cargo:rerun-if-changed={path}");
    let bytes = read(path).unwrap();
    let font = Face::parse(&bytes, 0).unwrap();
    let narrow = font.glyph_hor_advance(font.glyph_index('0').unwrap()).unwrap();
    let mut wide = BTreeSet::new();
    for table in font
        .tables()
        .cmap
        .unwrap()
        .subtables
        .into_iter()
        .filter(Subtable::is_unicode)
    {
        table.codepoints(|cp| {
            if let Some(c) = char::from_u32(cp)
                && c.width() == Some(1)
                && let Some(advance) = font.glyph_index(c).and_then(|id| font.glyph_hor_advance(id))
                && u32::from(advance) * 2 >= u32::from(narrow) * 3
            {
                wide.insert(c);
            }
        });
    }
    let mut ranges = Vec::new();
    for c in wide {
        if let Some((_, end)) = ranges.last_mut()
            && *end as u32 + 1 == c as u32
        {
            *end = c;
        } else {
            ranges.push((c, c));
        }
    }
    write(Path::new(&var_os("OUT_DIR").unwrap()).join("wide.rs"), format!("&{ranges:?}")).unwrap();

    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=untitled.rc");
        println!("cargo:rerun-if-changed=../../assets/icon/untitled.ico");
        compile("untitled.rc", NONE)
            .manifest_required()
            .expect("embed the Windows application icon");
    }
}
