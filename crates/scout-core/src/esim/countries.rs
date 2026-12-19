//! ISO 3166-1 alpha-2 country resolution, travel aliases, and named region
//! expansions for eSIM queries and curated TOML catalogs.

use std::collections::HashSet;
use thiserror::Error;
use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};

/// Hard upper bound on countries in a single `search_esims` query so the
/// exact 2D bitmask DP (`2^k` subsets) stays sub-millisecond.
pub const MAX_QUERY_COUNTRIES: usize = 10;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CountryError {
    #[error("at least one destination country is required")]
    Empty,
    #[error("at most {MAX_QUERY_COUNTRIES} countries can be compared in one query (got {0})")]
    TooMany(usize),
    #[error("unknown country '{0}'; pass an ISO-2 code (like JP, FR, US) or full English country name")]
    Unknown(String),
}

/// Normalise user input for case- and diacritic-insensitive matching.
fn normalise_key(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_space = true;
    for ch in raw.trim().nfd().filter(|c| !is_combining_mark(*c)) {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            out.push(c);
            last_space = false;
        } else if (c.is_whitespace() || matches!(c, '-' | '_' | '.' | '\'' | ',' | '&' | '(' | ')'))
            && !last_space
        {
            out.push(' ');
            last_space = true;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Resolve a single ISO-2 code, English country name, or common travel alias
/// to an uppercase ISO 3166-1 alpha-2 code.
pub fn resolve_country(input: &str) -> Result<String, CountryError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(CountryError::Unknown(input.to_string()));
    }

    // Fast path: 2-letter ASCII ISO-2 code.
    if trimmed.len() == 2 && trimmed.bytes().all(|b| b.is_ascii_alphabetic()) {
        let upper = trimmed.to_ascii_uppercase();
        if upper == "UK" {
            return Ok("GB".to_string());
        }
        if ISO_COUNTRIES.iter().any(|(code, _)| *code == upper) {
            return Ok(upper);
        }
    }

    let key = normalise_key(trimmed);
    if key.is_empty() {
        return Err(CountryError::Unknown(input.to_string()));
    }

    if let Some(&(_, code)) = ALIASES.iter().find(|(alias, _)| *alias == key) {
        return Ok(code.to_string());
    }

    for &(code, name) in ISO_COUNTRIES {
        if normalise_key(name) == key {
            return Ok(code.to_string());
        }
    }

    Err(CountryError::Unknown(trimmed.to_string()))
}

/// Resolve and deduplicate a list of destination countries while preserving
/// the caller's order, enforcing `1..=MAX_QUERY_COUNTRIES`.
pub fn resolve_countries(inputs: &[String]) -> Result<Vec<String>, CountryError> {
    if inputs.is_empty() {
        return Err(CountryError::Empty);
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(inputs.len());
    for raw in inputs {
        let code = resolve_country(raw)?;
        if seen.insert(code.clone()) {
            out.push(code);
        }
    }
    if out.is_empty() {
        return Err(CountryError::Empty);
    }
    if out.len() > MAX_QUERY_COUNTRIES {
        return Err(CountryError::TooMany(out.len()));
    }
    Ok(out)
}

/// Standard English name for an uppercase ISO-2 code, if known.
pub fn country_name(iso2: &str) -> Option<&'static str> {
    let upper = iso2.trim().to_ascii_uppercase();
    ISO_COUNTRIES
        .iter()
        .find(|(code, _)| *code == upper)
        .map(|(_, name)| *name)
}

/// Expand a named catalog region (used in curated TOML files) into its list of
/// ISO-2 country codes.
pub fn expand_region(region: &str) -> Option<&'static [&'static str]> {
    match normalise_key(region).as_str() {
        "europe" | "eu plus" | "europe eu" => Some(REGION_EUROPE),
        "europe extended" | "europe full" => Some(REGION_EUROPE_EXTENDED),
        "asia" | "asia pacific" | "apac" => Some(REGION_ASIA),
        "southeast asia" | "sea" => Some(REGION_SOUTHEAST_ASIA),
        "north america" => Some(REGION_NORTH_AMERICA),
        "latin america" | "latam" => Some(REGION_LATIN_AMERICA),
        "caribbean" | "caribbean islands" => Some(REGION_CARIBBEAN),
        "middle east" | "mena" | "middle east and north africa" => Some(REGION_MIDDLE_EAST),
        "oceania" => Some(REGION_OCEANIA),
        "africa" | "africa safari" => Some(REGION_AFRICA),
        "global" | "global major" | "worldwide" => Some(REGION_GLOBAL_MAJOR),
        _ => None,
    }
}

/// EU-27 + GB, CH, NO, IS, LI (32 countries — standard EU/EEA + UK/CH footprint).
const REGION_EUROPE: &[&str] = &[
    "AT", "BE", "BG", "CH", "CY", "CZ", "DE", "DK", "EE", "ES", "FI", "FR", "GB", "GR", "HR",
    "HU", "IE", "IS", "IT", "LI", "LT", "LU", "LV", "MT", "NL", "NO", "PL", "PT", "RO", "SE",
    "SI", "SK",
];

/// Europe + Turkey, Balkans, Ukraine, Moldova, Georgia, Albania (42 countries).
const REGION_EUROPE_EXTENDED: &[&str] = &[
    "AL", "AD", "AT", "BA", "BE", "BG", "CH", "CY", "CZ", "DE", "DK", "EE", "ES", "FI", "FR",
    "GB", "GE", "GR", "HR", "HU", "IE", "IS", "IT", "LI", "LT", "LU", "LV", "MD", "ME", "MK",
    "MT", "NL", "NO", "PL", "PT", "RO", "RS", "SE", "SI", "SK", "TR", "UA",
];

const REGION_ASIA: &[&str] = &[
    "BD", "CN", "HK", "ID", "IN", "JP", "KH", "KR", "LA", "LK", "MO", "MY", "PH", "PK", "SG",
    "TH", "TW", "VN",
];

const REGION_SOUTHEAST_ASIA: &[&str] = &[
    "BN", "ID", "KH", "LA", "MY", "PH", "SG", "TH", "VN",
];

const REGION_NORTH_AMERICA: &[&str] = &["CA", "MX", "US"];

const REGION_LATIN_AMERICA: &[&str] = &[
    "AR", "BO", "BR", "CL", "CO", "CR", "DO", "EC", "GT", "HN", "MX", "NI", "PA", "PE", "PR",
    "PY", "SV", "UY",
];

const REGION_CARIBBEAN: &[&str] = &[
    "AG", "AI", "AW", "BB", "BM", "BQ", "BS", "CW", "DM", "DO", "GD", "GP", "HT", "JM", "KN",
    "KY", "LC", "MF", "MQ", "MS", "PR", "SX", "TC", "TT", "VC", "VG", "VI",
];

const REGION_MIDDLE_EAST: &[&str] = &[
    "AE", "BH", "DZ", "EG", "IL", "JO", "KW", "LB", "MA", "OM", "PS", "QA", "SA", "TN", "TR",
];

const REGION_OCEANIA: &[&str] = &["AU", "FJ", "NZ"];

const REGION_AFRICA: &[&str] = &[
    "BW", "EG", "GH", "KE", "MA", "MU", "NA", "NG", "RW", "SN", "TN", "TZ", "UG", "ZA",
];

/// Broad worldwide travel footprint (~140 destinations covered by global eSIMs).
const REGION_GLOBAL_MAJOR: &[&str] = &[
    "AD", "AE", "AG", "AL", "AM", "AR", "AT", "AU", "AW", "AZ", "BA", "BB", "BD", "BE", "BG",
    "BH", "BM", "BN", "BO", "BR", "BS", "BW", "CA", "CH", "CI", "CL", "CM", "CN", "CO", "CR",
    "CW", "CY", "CZ", "DE", "DK", "DO", "DZ", "EC", "EE", "EG", "ES", "FI", "FJ", "FO", "FR",
    "GA", "GB", "GD", "GE", "GG", "GH", "GI", "GL", "GP", "GR", "GT", "GU", "HK", "HN", "HR",
    "HU", "ID", "IE", "IL", "IM", "IN", "IS", "IT", "JE", "JM", "JO", "JP", "KE", "KG", "KH",
    "KN", "KR", "KW", "KY", "KZ", "LA", "LC", "LI", "LK", "LT", "LU", "LV", "MA", "MC", "MD",
    "ME", "MG", "MK", "MN", "MO", "MQ", "MT", "MU", "MV", "MX", "MY", "NA", "NG", "NI", "NL",
    "NO", "NP", "NZ", "OM", "PA", "PE", "PH", "PK", "PL", "PR", "PT", "PY", "QA", "RE", "RO",
    "RS", "RW", "SA", "SC", "SE", "SG", "SI", "SK", "SN", "SV", "TC", "TH", "TJ", "TN", "TR",
    "TT", "TW", "TZ", "UA", "UG", "US", "UY", "UZ", "VC", "VG", "VI", "VN", "XK", "ZA", "ZM",
];

/// Common English and travel aliases (pre-normalised lowercase ASCII).
const ALIASES: &[(&str, &str)] = &[
    ("uk", "GB"),
    ("u k", "GB"),
    ("britain", "GB"),
    ("great britain", "GB"),
    ("united kingdom", "GB"),
    ("england", "GB"),
    ("scotland", "GB"),
    ("wales", "GB"),
    ("northern ireland", "GB"),
    ("us", "US"),
    ("u s", "US"),
    ("u s a", "US"),
    ("usa", "US"),
    ("united states", "US"),
    ("united states of america", "US"),
    ("america", "US"),
    ("south korea", "KR"),
    ("korea", "KR"),
    ("republic of korea", "KR"),
    ("rok", "KR"),
    ("north korea", "KP"),
    ("dprk", "KP"),
    ("uae", "AE"),
    ("u a e", "AE"),
    ("emirates", "AE"),
    ("united arab emirates", "AE"),
    ("czech republic", "CZ"),
    ("czechia", "CZ"),
    ("holland", "NL"),
    ("the netherlands", "NL"),
    ("netherlands", "NL"),
    ("turkey", "TR"),
    ("turkiye", "TR"),
    ("vietnam", "VN"),
    ("viet nam", "VN"),
    ("taiwan", "TW"),
    ("chinese taipei", "TW"),
    ("hong kong", "HK"),
    ("hong kong sar", "HK"),
    ("macau", "MO"),
    ("macao", "MO"),
    ("russia", "RU"),
    ("russian federation", "RU"),
    ("iran", "IR"),
    ("syria", "SY"),
    ("laos", "LA"),
    ("brunei", "BN"),
    ("bolivia", "BO"),
    ("venezuela", "VE"),
    ("tanzania", "TZ"),
    ("moldova", "MD"),
    ("palestine", "PS"),
    ("palestine state of", "PS"),
    ("ivory coast", "CI"),
    ("cote d ivoire", "CI"),
    ("cape verde", "CV"),
    ("cabo verde", "CV"),
    ("eswatini", "SZ"),
    ("swaziland", "SZ"),
    ("myanmar", "MM"),
    ("burma", "MM"),
    ("east timor", "TL"),
    ("timor leste", "TL"),
    ("bosnia", "BA"),
    ("bosnia and herzegovina", "BA"),
    ("bosnia herzegovina", "BA"),
    ("north macedonia", "MK"),
    ("macedonia", "MK"),
    ("congo", "CG"),
    ("dr congo", "CD"),
    ("drc", "CD"),
    ("democratic republic of the congo", "CD"),
    ("republic of the congo", "CG"),
    ("st lucia", "LC"),
    ("st kitts", "KN"),
    ("st kitts and nevis", "KN"),
    ("st vincent", "VC"),
    ("trinidad", "TT"),
    ("antigua", "AG"),
    ("bahamas", "BS"),
    ("the bahamas", "BS"),
    ("gambia", "GM"),
    ("the gambia", "GM"),
    ("philippines", "PH"),
    ("the philippines", "PH"),
    ("vatican", "VA"),
    ("vatican city", "VA"),
    ("holy see", "VA"),
    ("kosovo", "XK"),
    ("curacao", "CW"),
    ("reunion", "RE"),
    ("sao tome", "ST"),
    ("sao tome and principe", "ST"),
    ("slovak republic", "SK"),
    ("swiss", "CH"),
    ("sint maarten dutch part", "SX"),
    ("saint martin french part", "MF"),
    ("virgin islands u s", "VI"),
    ("us virgin islands", "VI"),
];

/// Full ISO 3166-1 alpha-2 table (plus `XK` for Kosovo, widely used by eSIM carriers).
const ISO_COUNTRIES: &[(&str, &str)] = &[
    ("AD", "Andorra"),
    ("AE", "United Arab Emirates"),
    ("AF", "Afghanistan"),
    ("AG", "Antigua and Barbuda"),
    ("AI", "Anguilla"),
    ("AL", "Albania"),
    ("AM", "Armenia"),
    ("AO", "Angola"),
    ("AQ", "Antarctica"),
    ("AR", "Argentina"),
    ("AS", "American Samoa"),
    ("AT", "Austria"),
    ("AU", "Australia"),
    ("AW", "Aruba"),
    ("AX", "Aland Islands"),
    ("AZ", "Azerbaijan"),
    ("BA", "Bosnia and Herzegovina"),
    ("BB", "Barbados"),
    ("BD", "Bangladesh"),
    ("BE", "Belgium"),
    ("BF", "Burkina Faso"),
    ("BG", "Bulgaria"),
    ("BH", "Bahrain"),
    ("BI", "Burundi"),
    ("BJ", "Benin"),
    ("BL", "Saint Barthelemy"),
    ("BM", "Bermuda"),
    ("BN", "Brunei Darussalam"),
    ("BO", "Bolivia"),
    ("BQ", "Bonaire, Sint Eustatius and Saba"),
    ("BR", "Brazil"),
    ("BS", "Bahamas"),
    ("BT", "Bhutan"),
    ("BV", "Bouvet Island"),
    ("BW", "Botswana"),
    ("BY", "Belarus"),
    ("BZ", "Belize"),
    ("CA", "Canada"),
    ("CC", "Cocos Islands"),
    ("CD", "Democratic Republic of the Congo"),
    ("CF", "Central African Republic"),
    ("CG", "Republic of the Congo"),
    ("CH", "Switzerland"),
    ("CI", "Cote d'Ivoire"),
    ("CK", "Cook Islands"),
    ("CL", "Chile"),
    ("CM", "Cameroon"),
    ("CN", "China"),
    ("CO", "Colombia"),
    ("CR", "Costa Rica"),
    ("CU", "Cuba"),
    ("CV", "Cabo Verde"),
    ("CW", "Curacao"),
    ("CX", "Christmas Island"),
    ("CY", "Cyprus"),
    ("CZ", "Czechia"),
    ("DE", "Germany"),
    ("DJ", "Djibouti"),
    ("DK", "Denmark"),
    ("DM", "Dominica"),
    ("DO", "Dominican Republic"),
    ("DZ", "Algeria"),
    ("EC", "Ecuador"),
    ("EE", "Estonia"),
    ("EG", "Egypt"),
    ("EH", "Western Sahara"),
    ("ER", "Eritrea"),
    ("ES", "Spain"),
    ("ET", "Ethiopia"),
    ("FI", "Finland"),
    ("FJ", "Fiji"),
    ("FK", "Falkland Islands"),
    ("FM", "Micronesia"),
    ("FO", "Faroe Islands"),
    ("FR", "France"),
    ("GA", "Gabon"),
    ("GB", "United Kingdom"),
    ("GD", "Grenada"),
    ("GE", "Georgia"),
    ("GF", "French Guiana"),
    ("GG", "Guernsey"),
    ("GH", "Ghana"),
    ("GI", "Gibraltar"),
    ("GL", "Greenland"),
    ("GM", "Gambia"),
    ("GN", "Guinea"),
    ("GP", "Guadeloupe"),
    ("GQ", "Equatorial Guinea"),
    ("GR", "Greece"),
    ("GS", "South Georgia and the South Sandwich Islands"),
    ("GT", "Guatemala"),
    ("GU", "Guam"),
    ("GW", "Guinea-Bissau"),
    ("GY", "Guyana"),
    ("HK", "Hong Kong"),
    ("HM", "Heard Island and McDonald Islands"),
    ("HN", "Honduras"),
    ("HR", "Croatia"),
    ("HT", "Haiti"),
    ("HU", "Hungary"),
    ("ID", "Indonesia"),
    ("IE", "Ireland"),
    ("IL", "Israel"),
    ("IM", "Isle of Man"),
    ("IN", "India"),
    ("IO", "British Indian Ocean Territory"),
    ("IQ", "Iraq"),
    ("IR", "Iran"),
    ("IS", "Iceland"),
    ("IT", "Italy"),
    ("JE", "Jersey"),
    ("JM", "Jamaica"),
    ("JO", "Jordan"),
    ("JP", "Japan"),
    ("KE", "Kenya"),
    ("KG", "Kyrgyzstan"),
    ("KH", "Cambodia"),
    ("KI", "Kiribati"),
    ("KM", "Comoros"),
    ("KN", "Saint Kitts and Nevis"),
    ("KP", "North Korea"),
    ("KR", "South Korea"),
    ("KW", "Kuwait"),
    ("KY", "Cayman Islands"),
    ("KZ", "Kazakhstan"),
    ("LA", "Laos"),
    ("LB", "Lebanon"),
    ("LC", "Saint Lucia"),
    ("LI", "Liechtenstein"),
    ("LK", "Sri Lanka"),
    ("LR", "Liberia"),
    ("LS", "Lesotho"),
    ("LT", "Lithuania"),
    ("LU", "Luxembourg"),
    ("LV", "Latvia"),
    ("LY", "Libya"),
    ("MA", "Morocco"),
    ("MC", "Monaco"),
    ("MD", "Moldova"),
    ("ME", "Montenegro"),
    ("MF", "Saint Martin"),
    ("MG", "Madagascar"),
    ("MH", "Marshall Islands"),
    ("MK", "North Macedonia"),
    ("ML", "Mali"),
    ("MM", "Myanmar"),
    ("MN", "Mongolia"),
    ("MO", "Macao"),
    ("MP", "Northern Mariana Islands"),
    ("MQ", "Martinique"),
    ("MR", "Mauritania"),
    ("MS", "Montserrat"),
    ("MT", "Malta"),
    ("MU", "Mauritius"),
    ("MV", "Maldives"),
    ("MW", "Malawi"),
    ("MX", "Mexico"),
    ("MY", "Malaysia"),
    ("MZ", "Mozambique"),
    ("NA", "Namibia"),
    ("NC", "New Caledonia"),
    ("NE", "Niger"),
    ("NF", "Norfolk Island"),
    ("NG", "Nigeria"),
    ("NI", "Nicaragua"),
    ("NL", "Netherlands"),
    ("NO", "Norway"),
    ("NP", "Nepal"),
    ("NR", "Nauru"),
    ("NU", "Niue"),
    ("NZ", "New Zealand"),
    ("OM", "Oman"),
    ("PA", "Panama"),
    ("PE", "Peru"),
    ("PF", "French Polynesia"),
    ("PG", "Papua New Guinea"),
    ("PH", "Philippines"),
    ("PK", "Pakistan"),
    ("PL", "Poland"),
    ("PM", "Saint Pierre and Miquelon"),
    ("PN", "Pitcairn"),
    ("PR", "Puerto Rico"),
    ("PS", "Palestine"),
    ("PT", "Portugal"),
    ("PW", "Palau"),
    ("PY", "Paraguay"),
    ("QA", "Qatar"),
    ("RE", "Reunion"),
    ("RO", "Romania"),
    ("RS", "Serbia"),
    ("RU", "Russia"),
    ("RW", "Rwanda"),
    ("SA", "Saudi Arabia"),
    ("SB", "Solomon Islands"),
    ("SC", "Seychelles"),
    ("SD", "Sudan"),
    ("SE", "Sweden"),
    ("SG", "Singapore"),
    ("SH", "Saint Helena"),
    ("SI", "Slovenia"),
    ("SJ", "Svalbard and Jan Mayen"),
    ("SK", "Slovakia"),
    ("SL", "Sierra Leone"),
    ("SM", "San Marino"),
    ("SN", "Senegal"),
    ("SO", "Somalia"),
    ("SR", "Suriname"),
    ("SS", "South Sudan"),
    ("ST", "Sao Tome and Principe"),
    ("SV", "El Salvador"),
    ("SX", "Sint Maarten"),
    ("SY", "Syria"),
    ("SZ", "Eswatini"),
    ("TC", "Turks and Caicos Islands"),
    ("TD", "Chad"),
    ("TF", "French Southern Territories"),
    ("TG", "Togo"),
    ("TH", "Thailand"),
    ("TJ", "Tajikistan"),
    ("TK", "Tokelau"),
    ("TL", "Timor-Leste"),
    ("TM", "Turkmenistan"),
    ("TN", "Tunisia"),
    ("TO", "Tonga"),
    ("TR", "Turkey"),
    ("TT", "Trinidad and Tobago"),
    ("TV", "Tuvalu"),
    ("TW", "Taiwan"),
    ("TZ", "Tanzania"),
    ("UA", "Ukraine"),
    ("UG", "Uganda"),
    ("UM", "United States Minor Outlying Islands"),
    ("US", "United States"),
    ("UY", "Uruguay"),
    ("UZ", "Uzbekistan"),
    ("VA", "Vatican City"),
    ("VC", "Saint Vincent and the Grenadines"),
    ("VE", "Venezuela"),
    ("VG", "British Virgin Islands"),
    ("VI", "U.S. Virgin Islands"),
    ("VN", "Vietnam"),
    ("VU", "Vanuatu"),
    ("WF", "Wallis and Futuna"),
    ("WS", "Samoa"),
    ("XK", "Kosovo"),
    ("YE", "Yemen"),
    ("YT", "Mayotte"),
    ("ZA", "South Africa"),
    ("ZM", "Zambia"),
    ("ZW", "Zimbabwe"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_iso_codes_names_and_travel_aliases() {
        for (raw, want) in [
            ("JP", "JP"),
            ("jp", "JP"),
            ("Japan", "JP"),
            ("UK", "GB"),
            ("Great Britain", "GB"),
            ("USA", "US"),
            ("U.S.A.", "US"),
            ("United States", "US"),
            ("South Korea", "KR"),
            ("UAE", "AE"),
            ("Czech Republic", "CZ"),
            ("Czechia", "CZ"),
            ("Türkiye", "TR"),
            ("Turkey", "TR"),
            ("Holland", "NL"),
            ("Côte d'Ivoire", "CI"),
            ("Hong Kong", "HK"),
            ("Taiwan", "TW"),
            ("Viet Nam", "VN"),
        ] {
            assert_eq!(resolve_country(raw).unwrap(), want, "failed for {raw}");
        }
    }

    #[test]
    fn unknown_country_names_offending_input() {
        let err = resolve_country("Atlantis").unwrap_err();
        assert_eq!(err, CountryError::Unknown("Atlantis".to_string()));
        assert!(err.to_string().contains("Atlantis"));
    }

    #[test]
    fn resolve_countries_deduplicates_and_enforces_bounds() {
        let list = vec!["Japan".into(), "JP".into(), "South Korea".into(), "kr".into()];
        assert_eq!(resolve_countries(&list).unwrap(), vec!["JP", "KR"]);

        assert_eq!(resolve_countries(&[]).unwrap_err(), CountryError::Empty);

        let eleven: Vec<String> = ["JP", "KR", "FR", "ES", "IT", "DE", "NL", "BE", "AT", "CH", "GB"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(resolve_countries(&eleven).unwrap_err(), CountryError::TooMany(11));
    }

    #[test]
    fn named_regions_expand_to_valid_iso_codes() {
        for region in [
            "europe",
            "europe_extended",
            "asia",
            "southeast_asia",
            "north_america",
            "latin_america",
            "middle_east",
            "oceania",
            "africa",
            "global_major",
        ] {
            let codes = expand_region(region).unwrap_or_else(|| panic!("missing region {region}"));
            assert!(!codes.is_empty());
            for code in codes {
                assert!(
                    resolve_country(code).is_ok(),
                    "region {region} contains unknown code {code}"
                );
            }
        }
    }
}
