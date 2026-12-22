//! City codes that stand for several airports.
//!
//! A traveller says "Milan" and the leg is written down as `MIL`; every
//! flight that answers lands at `MXP`, `LIN` or `BGY`. A leg to the city has
//! to accept all of them, and a leg to one airport has to accept only that
//! airport. This is the table that tells the two apart.
//!
//! It holds only IATA metropolitan codes with more than one commercial
//! airport. A code that is missing here behaves as it always did: an exact
//! match and nothing else.

/// A city code and the airports it covers.
const METRO: &[(&str, &[&str])] = &[
    ("BER", &["BER"]),
    ("BFS", &["BFS", "BHD"]),
    ("BJS", &["PEK", "PKX"]),
    ("BKK", &["BKK", "DMK"]),
    ("BUE", &["EZE", "AEP"]),
    ("BUH", &["OTP", "BBU"]),
    ("CHI", &["ORD", "MDW"]),
    ("DFW", &["DFW", "DAL"]),
    ("EAP", &["BSL", "MLH"]),
    ("GLA", &["GLA", "PIK"]),
    ("HOU", &["IAH", "HOU"]),
    ("IST", &["IST", "SAW"]),
    ("JKT", &["CGK", "HLP"]),
    ("KUL", &["KUL", "SZB"]),
    ("LON", &["LHR", "LGW", "STN", "LTN", "LCY", "SEN"]),
    ("MEL", &["MEL", "AVV"]),
    ("MIL", &["MXP", "LIN", "BGY"]),
    ("MOW", &["SVO", "DME", "VKO", "ZIA"]),
    ("NYC", &["JFK", "LGA", "EWR"]),
    ("OSA", &["KIX", "ITM", "UKB"]),
    ("PAR", &["CDG", "ORY", "BVA"]),
    ("REK", &["KEF", "RKV"]),
    ("RIO", &["GIG", "SDU"]),
    ("ROM", &["FCO", "CIA"]),
    ("SAO", &["GRU", "CGH", "VCP"]),
    ("SEL", &["ICN", "GMP"]),
    ("SHA", &["PVG", "SHA"]),
    ("SPK", &["CTS", "OKD"]),
    ("STO", &["ARN", "BMA", "NYO", "VST"]),
    ("TCI", &["TFN", "TFS"]),
    ("TPE", &["TPE", "TSA"]),
    ("TYO", &["NRT", "HND"]),
    ("WAS", &["IAD", "DCA", "BWI"]),
    ("YMQ", &["YUL", "YMX"]),
    ("YTO", &["YYZ", "YTZ"]),
];

/// Whether a flight using `airport` belongs on a leg written as `place`.
///
/// True when they are the same code, or when `place` is a city code and
/// `airport` is one of that city's airports. Never the other way round: a
/// leg pinned to `MXP` does not take a flight to `LIN`.
pub fn covers(place: &str, airport: &str) -> bool {
    place == airport
        || METRO.iter().any(|(city, airports)| *city == place && airports.contains(&airport))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_city_covers_its_airports_and_an_airport_covers_only_itself() {
        assert!(covers("MIL", "MXP"));
        assert!(covers("MIL", "LIN"));
        assert!(covers("AMS", "AMS"));
        assert!(!covers("MXP", "LIN"));
        assert!(!covers("MXP", "MIL"));
        assert!(!covers("MIL", "FCO"));
    }

    #[test]
    fn a_code_that_is_both_a_city_and_an_airport_covers_the_city() {
        assert!(covers("BKK", "DMK"));
        assert!(covers("BKK", "BKK"));
        assert!(!covers("DMK", "BKK"));
    }

    #[test]
    fn an_unknown_code_is_an_exact_match_and_nothing_else() {
        assert!(covers("XYZ", "XYZ"));
        assert!(!covers("XYZ", "AMS"));
        assert!(!covers("", "AMS"));
    }

    #[test]
    fn the_table_is_three_letter_codes_and_names_no_city_twice() {
        let mut seen = std::collections::HashSet::new();
        for (city, airports) in METRO {
            assert!(seen.insert(*city), "{city} is listed twice");
            assert!(!airports.is_empty());
            for code in std::iter::once(city).chain(airports.iter()) {
                assert!(code.len() == 3 && code.chars().all(|c| c.is_ascii_uppercase()), "{code}");
            }
        }
    }
}
