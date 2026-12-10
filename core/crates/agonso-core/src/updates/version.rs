//! Release version numbers (`major.minor.patch[-pre]`).

use std::{cmp::Ordering, fmt, str::FromStr};

use anyhow::{Context, Result, bail};

/// A semantic version. Pre-releases (`0.4.0-beta.1`) sort before the release
/// they lead up to; two pre-release tags are compared as plain strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl FromStr for Version {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let s = s.trim().trim_start_matches('v');
        let (core, pre) = match s.split_once('-') {
            Some((core, pre)) if !pre.is_empty() => (core, Some(pre.to_string())),
            Some(_) => bail!("empty pre-release in version '{s}'"),
            None => (s, None),
        };
        let mut parts = core.split('.');
        let mut next = |name: &str| -> Result<u64> {
            parts
                .next()
                .with_context(|| format!("version '{s}' has no {name} number"))?
                .parse()
                .with_context(|| format!("invalid {name} number in version '{s}'"))
        };
        let version = Version {
            major: next("major")?,
            minor: next("minor")?,
            patch: next("patch")?,
            pre,
        };
        if parts.next().is_some() {
            bail!("version '{s}' has more than three numbers");
        }
        Ok(version)
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = &self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

/// `candidate` is a newer version than `current`.
pub fn is_newer(candidate: &str, current: &str) -> Result<bool> {
    Ok(candidate.parse::<Version>()? > current.parse::<Version>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordering() {
        assert!(is_newer("0.3.1", "0.3.0").unwrap());
        assert!(is_newer("0.10.0", "0.9.9").unwrap());
        assert!(is_newer("1.0.0", "1.0.0-rc.1").unwrap());
        assert!(!is_newer("1.0.0-rc.1", "1.0.0").unwrap());
        assert!(!is_newer("0.3.0", "0.3.0").unwrap());
        assert!(!is_newer("v0.2.9", "0.3.0").unwrap());
        assert!("0.3".parse::<Version>().is_err());
        assert!("0.3.0.1".parse::<Version>().is_err());
        assert_eq!(
            "v1.2.3-beta".parse::<Version>().unwrap().to_string(),
            "1.2.3-beta"
        );
    }
}
