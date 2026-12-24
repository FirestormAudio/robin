//! Folders outside the workspace, which each computer may have somewhere else.
use super::*;

/// Where a folder can be. The first of these whose variable is set counts, or that has none.
#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "Text")]
pub struct Folder(Vec<Place>);

#[derive(Debug, Clone)]
struct Place {
    /// An environment variable with a folder that `path` starts from, instead of the workspace.
    variable: Option<String>,
    path: String,
}

#[derive(Deserialize)]
#[serde(untagged, expecting = "expected a folder or a list of folders")]
enum Text {
    One(String),
    List(Vec<String>),
}

impl Folder {
    /// Its path, by `variables`. It need not exist.
    pub fn find(&self, root: &Path, variables: impl Fn(&str) -> Option<PathBuf>) -> Result<PathBuf> {
        let at = |place: &Place| match &place.variable {
            None => Some(root.join(&place.path)),
            Some(name) => {
                let start = variables(name).filter(|folder| !folder.as_os_str().is_empty())?;
                // Joining nothing would end it with a slash.
                Some(if place.path.is_empty() { root.join(start) } else { root.join(start).join(&place.path) })
            }
        };
        match self.0.iter().find_map(at) {
            Some(path) => Ok(path),
            None => {
                let names: Vec<&str> = self.0.iter().filter_map(|place| place.variable.as_deref()).collect();
                fail!("set the environment variable {} to a folder", names.join(" or "))
            }
        }
    }
}

impl TryFrom<Text> for Folder {
    type Error = Error;

    fn try_from(text: Text) -> Result<Folder> {
        let texts = match text {
            Text::One(text) => vec![text],
            Text::List(texts) => texts,
        };
        let places = texts.iter().map(|text| Place::parse(text)).collect::<Result<Vec<_>>>()?;
        let Some((_, before)) = places.split_last() else {
            fail!("there has to be a folder");
        };
        if let Some(at) = before.iter().position(|place| place.variable.is_none()) {
            fail!("`{}` is never used, since `{}` before it needs no variable", texts[at + 1], texts[at]);
        }
        Ok(Folder(places))
    }
}

impl Place {
    /// Reads `path`, `$VARIABLE` or `$VARIABLE/path`.
    fn parse(text: &str) -> Result<Place> {
        let (variable, path) = match text.strip_prefix('$') {
            None => (None, text),
            Some(rest) => {
                let (name, path) = rest.split_once('/').unwrap_or((rest, ""));
                let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
                if !name.chars().all(is_name) || name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
                    fail!("`{text}`: `$` needs a variable's name after it, and then a `/` or nothing");
                }
                (Some(name.to_string()), path)
            }
        };
        if text.is_empty() {
            fail!("a folder's name is empty");
        }
        if path.contains('$') {
            fail!("`{text}`: a variable can only come first");
        }
        Ok(Place { variable, path: path.into() })
    }
}
