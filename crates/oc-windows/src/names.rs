//! What kind of device a Bluetooth name suggests (same rules as the Mac host).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Guess {
    Iphone,
    Ipad,
    Android,
    AndroidTablet,
    Tv,
    /// Windows' default names ("LAPTOP-8F2K1", "DESKTOP-…"), MacBooks, Chromebooks.
    Computer,
    Unknown,
}

pub fn guess(name: &str) -> Guess {
    let n = name.to_lowercase();
    if n.contains("iphone") {
        Guess::Iphone
    } else if n.contains("ipad") {
        Guess::Ipad
    } else if n.contains("chromecast")
        || n.contains("google tv")
        || n.contains("shield")
        || n.contains("fire tv")
        || n.contains("bravia")
        || n.split(|c: char| !c.is_alphanumeric()).any(|w| w == "tv")
    {
        Guess::Tv
    } else if ["galaxy tab", "pixel tablet", "redmi pad", "xiaomi pad", "oneplus pad", "lenovo tab"].iter().any(|w| n.contains(w)) {
        Guess::AndroidTablet
    } else if [
        "redmi", "poco", "xiaomi", "pixel ", "galaxy ", "samsung", "sm-", "moto ", "oneplus", "realme", "oppo ", "vivo ",
        "nothing phone", "android",
    ]
    .iter()
    .any(|w| n.contains(w))
        || n == "pixel"
    {
        Guess::Android
    } else if n.starts_with("laptop-")
        || n.starts_with("desktop-")
        || ["laptop", "macbook", "imac", "mac mini", "chromebook", "thinkpad", "surface"].iter().any(|w| n.contains(w))
    {
        Guess::Computer
    } else {
        Guess::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_names_are_recognised() {
        assert_eq!(guess("mahendra’s iPhone"), Guess::Iphone);
        assert_eq!(guess("Mahendra's iPad Pro"), Guess::Ipad);
        assert_eq!(guess("Redmi 13C 5G"), Guess::Android);
        assert_eq!(guess("Galaxy Tab S9"), Guess::AndroidTablet);
        assert_eq!(guess("Priya's MacBook Air"), Guess::Computer);
        assert_eq!(guess("LAPTOP-8F2K1QX"), Guess::Computer);
        assert_eq!(guess("Living Room Display"), Guess::Unknown);
        assert_eq!(guess("Living Room TV"), Guess::Tv);
        assert_eq!(guess("[TV] Samsung 7 Series"), Guess::Tv);
        assert_eq!(guess("Chromecast"), Guess::Tv);
    }
}
