use std::env;
use std::fmt;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    NotANumber(&'static str),
    Invalid(&'static str),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::NotANumber(name) => write!(f, "{name} no es un número"),
            ConfigError::Invalid(name) => write!(f, "{name} no es válido"),
        }
    }
}

impl std::error::Error for ConfigError {}

pub trait Source {
    fn get(&self, name: &str) -> Option<String>;
}

pub struct Process;

impl Source for Process {
    fn get(&self, name: &str) -> Option<String> {
        env::var(name).ok().filter(|value| !value.is_empty())
    }
}

impl Source for [(&str, &str)] {
    fn get(&self, name: &str) -> Option<String> {
        self.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_string())
            .filter(|value| !value.is_empty())
    }
}

pub fn entero(
    source: &(impl Source + ?Sized),
    name: &'static str,
    default: u64,
) -> Result<u64, ConfigError> {
    match source.get(name) {
        Some(value) => value
            .trim()
            .parse::<u64>()
            .map_err(|_| ConfigError::NotANumber(name)),
        None => Ok(default),
    }
}

pub fn seconds(
    source: &(impl Source + ?Sized),
    name: &'static str,
    default: Duration,
) -> Result<Duration, ConfigError> {
    match source.get(name) {
        Some(value) => value
            .trim()
            .parse::<u64>()
            .map(Duration::from_secs)
            .map_err(|_| ConfigError::NotANumber(name)),
        None => Ok(default),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_fall_back_to_the_default() {
        let source: &[(&str, &str)] = &[("A", "5"), ("B", "medio minuto")];
        let default = Duration::from_secs(30);
        assert_eq!(seconds(source, "A", default), Ok(Duration::from_secs(5)));
        assert_eq!(seconds(source, "C", default), Ok(default));
        assert_eq!(
            seconds(source, "B", default),
            Err(ConfigError::NotANumber("B"))
        );
    }
}
