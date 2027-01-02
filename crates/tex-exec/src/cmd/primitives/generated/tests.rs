use super::*;

#[test]
fn profile_registration_views_preserve_source_order_and_policy() {
    for profile in [
        PrimitiveProfile::Tex82,
        PrimitiveProfile::Etex26,
        PrimitiveProfile::LatexCompatibility,
        PrimitiveProfile::Pdftex14029,
    ] {
        let expected = metadata()
            .flat_map(|row| {
                row.spellings
                    .iter()
                    .filter(move |spelling| primitive_profile(spelling.set) == profile)
                    .map(move |spelling| (spelling.name, row.meaning))
            })
            .collect::<Vec<_>>();
        for policy in [
            InstallationPolicy::INITEX,
            InstallationPolicy::FORMAT_REGISTRY,
        ] {
            let actual = primitive_registrations(profile, policy)
                .map(|row| (row.name, row.meaning))
                .collect::<Vec<_>>();
            assert_eq!(actual, expected, "{profile:?} {policy:?}");
        }
    }
}

#[test]
fn standard_pdftex_does_not_advertise_optional_enctex() {
    // enctex2.ch [49.1219] registers mubyte only when enctex_p is enabled.
    // Standard TeX Live latex/pdflatex formats do not pass -enc.
    for policy in [
        InstallationPolicy::INITEX,
        InstallationPolicy::FORMAT_REGISTRY,
    ] {
        assert!(
            primitive_registrations(PrimitiveProfile::Pdftex14029, policy)
                .all(|row| row.name != "mubyte")
        );
    }
}

#[test]
fn exceptional_catalogue_covers_frozen_private_and_profile_meanings() {
    let tex82 = special_primitive_views(PrimitiveProfile::Tex82).collect::<Vec<_>>();
    assert_eq!(
        tex82
            .iter()
            .find(|row| row.name == "nullfont")
            .expect("nullfont catalogue row")
            .meaning,
        Some(Meaning::Font(tex_state::font::NULL_FONT))
    );
    assert_eq!(
        tex82
            .iter()
            .find(|row| row.name == "endwrite")
            .expect("endwrite catalogue row")
            .meaning,
        None
    );
    for name in ["relax", "pagegoal", "deadcycles", "badness", "inputlineno"] {
        assert!(tex82.iter().any(|row| row.name == name), "{name}");
    }

    let pdftex = primitive_names(PrimitiveProfile::Pdftex14029);
    assert_eq!(pdftex.len(), 159);
    for name in [
        "partokencontext",
        "pdfoptionpdfminorversion",
        "pdfminorversion",
        "pdflastxform",
        "pdftexversion",
        "pdfpkmode",
    ] {
        assert!(pdftex.binary_search(&name).is_ok(), "{name}");
    }
}
