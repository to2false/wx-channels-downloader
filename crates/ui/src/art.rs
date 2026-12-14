use nsh_core::{element::ImageSrc, prelude::*};

pub const LOGO: &str = include_str!("../../../assets/icon.svg");
pub const TRAY: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M12 2v13m-6-6 6 6 6-6M3 15v3q0 3 3 3h12q3 0 3-3v-3" stroke="black" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" fill="none"/></svg>"#;

const EMPTY: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 216 152">
<defs>
<linearGradient id="paper" x1=".2" y1="0" x2=".8" y2="1"><stop stop-color="#fff"/><stop offset="1" stop-color="#ffe2c8"/></linearGradient>
<linearGradient id="front" x2=".2" y2="1"><stop stop-color="#ffad69"/><stop offset="1" stop-color="#f57336"/></linearGradient>
</defs>
<ellipse cx="108" cy="135" rx="72" ry="7" fill="#94431d" opacity=".09"/>
<circle cx="107" cy="75" r="69" fill="#fc9143" opacity=".09"/>
<path d="M35 78L51 56Q54 52 61 52H155Q162 52 165 56L181 78V113H35Z" fill="#cf5224"/>
<g transform="rotate(-10 104 77)">
<rect x="67" y="17" width="82" height="94" rx="10" fill="url(#paper)" stroke="#f3c6a2" stroke-width="2"/>
<rect x="78" y="29" width="60" height="41" rx="6" fill="#ffd8b6"/>
<path d="M103 41Q100 40 100 43V57Q100 60 103 59L116 51Q118 50 116 49Z" fill="#ef642a"/>
<path stroke="#efbb97" stroke-linecap="round" stroke-width="4" d="M81 80h46M81 89h30"/>
</g>
<path d="M38 77H80Q85 77 87 83L89 88Q91 94 98 94H118Q125 94 127 88L129 83Q131 77 136 77H178Q185 77 183 86L177 122Q176 131 166 131H50Q40 131 39 122L33 86Q31 77 38 77Z" fill="url(#front)"/>
<path d="M96 111h24" stroke="#fff" stroke-width="5" stroke-linecap="round"/>
<path d="M43 23v16m-8-8h16M177 35v10m-5-5h10" stroke="#ffab67" stroke-width="3" stroke-linecap="round"/>
<circle cx="193" cy="65" r="3" fill="#ffc78e"/><circle cx="24" cy="56" r="3" fill="#ef8757"/>
</svg>"##;

pub fn illustration() -> impl IntoElement {
    svg(ImageSrc::svg_markup(EMPTY)).w(px(166.)).h(px(117.))
}

pub fn icon(path: &'static str, active: bool) -> impl IntoElement {
    svg(move || {
        let color = match (active, dark()) {
            (true, true) => "#ff965f", (true, false) => "#ca4818",
            (false, true) => "#c3c4ca", (false, false) => "#5b6070",
        };
        ImageSrc::svg_markup(&format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path stroke="{color}" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" fill="none" d="{path}"/></svg>"#))
    }).w(px(18.)).h(px(18.))
}
