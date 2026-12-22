use history::Error;

pub const SCOPE: Error = Error::new(
    403,
    "invalid_scope",
    "Select only the approved root files, docs/, scripts/ and skill resources.",
);
pub const STRUCTURE: Error = Error::new(
    422,
    "invalid_resource",
    "Check skill metadata, repository catalog, file modes and path collisions.",
);
