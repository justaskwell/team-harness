use history::Error;

pub const SCOPE: Error = Error::new(
    403,
    "invalid_scope",
    "Match the selected workspace files and exclude local roots and Git metadata.",
);
pub const STRUCTURE: Error = Error::new(
    422,
    "invalid_resource",
    "Check skill metadata, repository catalog, file modes and path collisions.",
);
