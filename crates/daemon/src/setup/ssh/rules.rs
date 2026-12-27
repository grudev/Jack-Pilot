//! What the settings file of the setup says: keys only, and who may log in from where.
//!
//! The file is made from checked parts, and nothing that a person typed gets into it in any other way. A file
//! that this code would write differently is not from the setup.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr};

/// What the file begins with, and what sshd must say about it.
const TOP: &str = "# Written by `jack-pilot setup`. To take it back: `jack-pilot setup --undo`\n\
                   PasswordAuthentication no\n\
                   KbdInteractiveAuthentication no\n\
                   AllowUsers";

/// The blocks from which a login can be allowed at all. The last one is what some VPNs give out.
const PRIVATE: [Range; 4] = [
    Range::fixed([10, 0, 0, 0], 8),
    Range::fixed([172, 16, 0, 0], 12),
    Range::fixed([192, 168, 0, 0], 16),
    Range::fixed([100, 64, 0, 0], 10),
];

/// An address of nobody, from the block for documentation. No [`Range`] can hold it.
pub const OUTSIDE: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 10);

/// Private IPv4 addresses with the same first bits. The other bits are zero, because sshd ignores a range
/// with others.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Range {
    base: Ipv4Addr,
    length: u8,
}

impl Range {
    const fn fixed([a, b, c, d]: [u8; 4], length: u8) -> Self {
        Self {
            base: Ipv4Addr::new(a, b, c, d),
            length,
        }
    }

    /// The range of this length with this address in it. `None` if a part of it is not private.
    pub fn around(addr: Ipv4Addr, length: u8) -> Option<Self> {
        if length > 32 {
            return None;
        }
        let base = Ipv4Addr::from_bits(addr.to_bits() & mask(length));
        let range = Self { base, length };
        let inside = |block: &Range| block.length <= length && block.holds(base);
        PRIVATE.iter().any(inside).then_some(range)
    }

    /// From `192.0.2.0/24` or a single address, both only if they are private.
    pub fn parse(text: &str) -> Option<Self> {
        let (addr, length) = match text.split_once('/') {
            // `parse` takes a plus sign too.
            Some((addr, length)) if length.bytes().all(|b| b.is_ascii_digit()) => {
                (addr, length.parse().ok()?)
            }
            Some(_) => return None,
            None => (text, 32),
        };
        Self::around(addr.parse().ok()?, length)
    }

    pub fn holds(&self, addr: Ipv4Addr) -> bool {
        addr.to_bits() & mask(self.length) == self.base.to_bits()
    }

    /// One address in it, for a check.
    fn sample(&self) -> Ipv4Addr {
        match self.length {
            32 => self.base,
            _ => Ipv4Addr::from_bits(self.base.to_bits() | 1),
        }
    }
}

const fn mask(length: u8) -> u32 {
    match length {
        0 => 0,
        _ => u32::MAX << (32 - length),
    }
}

impl fmt::Display for Range {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}/{}", self.base, self.length)
    }
}

/// Who may log in, and from where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rules {
    user: String,
    ranges: Vec<Range>,
}

impl Rules {
    /// `None` without a range, or with a name that could mean more to sshd than one account.
    pub fn new(user: &str, mut ranges: Vec<Range>) -> Option<Self> {
        ranges.sort_unstable();
        ranges.dedup();
        let user = user.to_string();
        (is_plain(&user) && !ranges.is_empty()).then_some(Self { user, ranges })
    }

    /// From the text of a file. `None` if the setup would not write exactly this.
    pub fn parse(text: &str) -> Option<Self> {
        let list = text.strip_prefix(TOP)?;
        let mut user = None;
        let mut ranges = Vec::new();
        for one in list.split_whitespace() {
            let (name, range) = one.split_once('@')?;
            if *user.get_or_insert(name) != name {
                return None;
            }
            ranges.push(Range::parse(range)?);
        }
        let rules = Self::new(user?, ranges)?;
        (rules.text() == text).then_some(rules)
    }

    pub fn text(&self) -> String {
        format!("{TOP} {}\n", self.allowed().join(" "))
    }

    /// Each one as sshd reads it.
    pub fn allowed(&self) -> Vec<String> {
        let one = |range: &Range| format!("{}@{range}", self.user);
        self.ranges.iter().map(one).collect()
    }

    pub fn user(&self) -> &str {
        &self.user
    }

    pub fn hold(&self, addr: IpAddr) -> bool {
        match addr.to_canonical() {
            IpAddr::V4(addr) => self.ranges.iter().any(|range| range.holds(addr)),
            IpAddr::V6(_) => false,
        }
    }

    /// One address in each range.
    pub fn samples(&self) -> Vec<Ipv4Addr> {
        self.ranges.iter().map(Range::sample).collect()
    }

    /// The ranges, for a person.
    pub fn places(&self) -> String {
        let all: Vec<_> = self.ranges.iter().map(ToString::to_string).collect();
        all.join(", ")
    }
}

/// In a pattern of sshd, `*`, `?`, `!` and `@` have a meaning, and a space ends it.
fn is_plain(name: &str) -> bool {
    let first = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let rest = |b: u8| first(b) || b == b'.' || b == b'-';
    name.len() <= 64 && name.bytes().next().is_some_and(first) && name.bytes().all(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(text: &str) -> Range {
        Range::parse(text).unwrap_or_else(|| panic!("{text}"))
    }

    #[test]
    fn setup_ssh_only_private_ranges_are_taken() {
        for (typed, meant) in [
            ("10.77.0.0/24", "10.77.0.0/24"),
            ("10.77.0.10/24", "10.77.0.0/24"),
            ("192.168.7.20", "192.168.7.20/32"),
            ("10.0.0.0/8", "10.0.0.0/8"),
        ] {
            assert_eq!(range(typed).to_string(), meant);
        }
        for bad in [
            "",
            "0.0.0.0/0",
            "10.0.0.0/7",
            "10.77.0.0/0",
            "10.77.0.0/33",
            "10.77.0.0/+24",
            "10.77.0.0/",
            "10.77.0.0/24/8",
            "192.168.0.0/15",
            "192.0.2.0/24",
            "198.51.100.7",
            "203.0.113.0/24",
            "127.0.0.1",
            "10.77.0",
            "010.77.0.1",
            "10.77.0.*",
            "!10.77.0.1",
            " 10.77.0.1",
            "10.77.0.1,10.77.0.2",
            "::1",
        ] {
            assert_eq!(Range::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn setup_ssh_a_range_holds_its_addresses_and_no_other() {
        let addr = |text: &str| text.parse::<IpAddr>().unwrap();
        let ranges = vec![range("10.77.0.64/26"), range("192.168.7.20")];
        let rules = Rules::new("dev", ranges).unwrap();
        for inside in [
            "10.77.0.64",
            "10.77.0.127",
            "192.168.7.20",
            "::ffff:10.77.0.70",
        ] {
            assert!(rules.hold(addr(inside)), "{inside}");
        }
        for outside in [
            "10.77.0.128",
            "10.77.0.63",
            "192.168.7.21",
            "192.0.2.10",
            "::1",
        ] {
            assert!(!rules.hold(addr(outside)), "{outside}");
        }
        for text in [
            "10.0.0.0/8",
            "172.16.0.0/12",
            "192.168.0.0/16",
            "192.168.7.20",
            "10.77.0.4/31",
        ] {
            let rules = Rules::new("dev", vec![range(text)]).unwrap();
            assert!(rules.hold(rules.samples()[0].into()), "{text}");
            assert!(!rules.hold(OUTSIDE.into()), "{text}");
        }
    }

    #[test]
    fn setup_ssh_only_our_own_file_is_read_back() {
        let ranges = vec![
            range("192.168.7.0/24"),
            range("10.77.0.0/24"),
            range("10.77.0.0/24"),
        ];
        let rules = Rules::new("dev", ranges).unwrap();
        let text = rules.text();
        assert!(
            text.ends_with("\nAllowUsers dev@10.77.0.0/24 dev@192.168.7.0/24\n"),
            "{text}"
        );
        assert_eq!(Rules::parse(&text), Some(rules));
        for other in [
            text.replace("PasswordAuthentication no", "PasswordAuthentication yes"),
            text.replace("dev@10", "* dev@10"),
            text.replace("dev@10.77.0.0/24", "root@10.77.0.0/24"),
            text.replace("10.77.0.0/24", "10.77.0.9/24"),
            format!("{text}\n"),
            format!("{text}PermitRootLogin yes\n"),
            String::new(),
        ] {
            assert_eq!(Rules::parse(&other), None, "{other}");
        }
    }

    #[test]
    fn setup_ssh_a_name_that_means_more_to_sshd_is_refused() {
        let one = || vec![range("10.77.0.0/24")];
        for good in ["dev", "_dev", "Dev.One-2"] {
            assert!(Rules::new(good, one()).is_some(), "{good}");
        }
        for bad in [
            "", "*", "de?", "!dev", "a b", "a@b", "-dev", ".dev", "dév", "a\nb", "a,b", "a\"",
            "a#b",
        ] {
            assert!(Rules::new(bad, one()).is_none(), "{bad:?}");
        }
        assert!(Rules::new("dev", Vec::new()).is_none());
    }
}
