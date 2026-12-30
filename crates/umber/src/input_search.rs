use std::io;
use std::path::{Path, PathBuf};

#[cfg(not(target_arch = "wasm32"))]
use tex_state::World;
use tex_state::{FileContent, InputDependencyAccess, InputDependencyOutcome};

/// Ordered search can continue past a candidate that is absent, but an
/// inaccessible candidate must not be reported as an authoritative miss.
/// Keep every candidate error so a later candidate can still win according to
/// the existing search order while preserving the first real host failure if
/// no candidate succeeds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WorldSearchError {
    pub(crate) failures: Vec<(PathBuf, tex_state::WorldError)>,
}

impl WorldSearchError {
    #[must_use]
    pub(crate) fn is_authoritative_not_found(&self) -> bool {
        !self.failures.is_empty()
            && self
                .failures
                .iter()
                .all(|(_, error)| error.io_error_kind() == Some(io::ErrorKind::NotFound))
    }

    #[must_use]
    pub(crate) fn first_non_not_found(
        &self,
    ) -> Option<(&Path, io::ErrorKind, &tex_state::WorldError)> {
        self.failures.iter().find_map(|(path, error)| {
            (error.io_error_kind() != Some(io::ErrorKind::NotFound)).then_some((
                path.as_path(),
                error.io_error_kind().unwrap_or(io::ErrorKind::Other),
                error,
            ))
        })
    }
}

impl std::fmt::Display for WorldSearchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut failures = self.failures.iter();
        if let Some((path, error)) = failures.next() {
            write!(formatter, "{} ({error})", path.display())?;
        }
        for (path, error) in failures {
            write!(formatter, "; {} ({error})", path.display())?;
        }
        Ok(())
    }
}

impl std::error::Error for WorldSearchError {}

#[cfg(unix)]
pub(crate) enum LocalCasefoldSearchError {
    World(WorldSearchError),
    Directory { path: PathBuf, source: io::Error },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum RestrictedPipeError {
    Invalid(String),
    Search(WorldSearchError),
}

impl std::fmt::Display for RestrictedPipeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) => formatter.write_str(message),
            Self::Search(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for RestrictedPipeError {}

/// Ordered host-side policy for resolving TeX `\input` files.
///
/// TeX first tries the user area and, for names without an explicit area,
/// retries a configured system area. Umber models the user area as the
/// principal input's directory and accepts an ordered list of system areas
/// from the driver.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TexInputSearchPath {
    user_area: PathBuf,
    system_areas: Vec<PathBuf>,
}

/// Ordered host-side policy for resolving TFM font files.
///
/// Area-less font names probe the principal input's directory first and then
/// the configured TeX font areas. Names with an explicit area are used as
/// written, matching TeX82's `read_font_info` split between `aire` and the
/// configured `TEX_font_area`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TexFontSearchPath {
    user_area: PathBuf,
    system_areas: Vec<PathBuf>,
}

impl TexInputSearchPath {
    #[must_use]
    pub fn new(
        user_area: impl Into<PathBuf>,
        system_areas: impl IntoIterator<Item = PathBuf>,
    ) -> Self {
        Self {
            user_area: user_area.into(),
            system_areas: system_areas.into_iter().collect(),
        }
    }

    #[cfg(all(not(target_arch = "wasm32"), any(test, not(unix))))]
    pub(crate) fn read_from_world_detailed(
        &self,
        world: &mut World,
        name: &str,
    ) -> Result<FileContent, WorldSearchError> {
        read_first_world_detailed(world, self.candidates(name))
    }

    /// Kpathsea's configured Unix fallback retries only the final filename
    /// component after the complete exact search has failed. This host-only
    /// path is used for local TeX inputs and images; distribution lookups
    /// retain their authenticated catalogue names.
    #[cfg(unix)]
    pub(crate) fn read_local_casefold_detailed(
        &self,
        world: &mut World,
        name: &str,
    ) -> Result<FileContent, LocalCasefoldSearchError> {
        let candidates = self.candidates(name);
        let mut exact_error = match read_first_world_detailed(world, candidates.clone()) {
            Ok(content) => return Ok(content),
            Err(error) => error,
        };
        let mut directory_failure = None;
        use std::os::unix::ffi::OsStrExt;
        for candidate in candidates {
            let Some(wanted) = candidate.file_name() else {
                continue;
            };
            let parent = candidate.parent().unwrap_or_else(|| Path::new("."));
            let entries = match std::fs::read_dir(parent) {
                Ok(entries) => entries,
                Err(source) => {
                    if source.kind() != io::ErrorKind::NotFound && directory_failure.is_none() {
                        directory_failure = Some((parent.to_owned(), source));
                    }
                    continue;
                }
            };
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(source) => {
                        if source.kind() != io::ErrorKind::NotFound && directory_failure.is_none() {
                            directory_failure = Some((parent.to_owned(), source));
                        }
                        continue;
                    }
                };
                if entry
                    .file_name()
                    .as_bytes()
                    .eq_ignore_ascii_case(wanted.as_bytes())
                {
                    let path = entry.path();
                    match world.read_file(&path) {
                        Ok(content) => return Ok(content),
                        Err(error) => exact_error.failures.push((path, error)),
                    }
                }
            }
        }
        if exact_error.first_non_not_found().is_some() {
            Err(LocalCasefoldSearchError::World(exact_error))
        } else if let Some((path, source)) = directory_failure {
            Err(LocalCasefoldSearchError::Directory { path, source })
        } else {
            Err(LocalCasefoldSearchError::World(exact_error))
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn candidates(&self, name: &str) -> Vec<PathBuf> {
        let name = Path::new(name);
        let requested = with_default_extension(name, "tex");
        let mut candidates = search_candidates(&self.user_area, &self.system_areas, &requested);
        if name.extension().is_some_and(|extension| extension != "tex") {
            for candidate in search_candidates(
                &self.user_area,
                &self.system_areas,
                &append_extension(name, "tex"),
            ) {
                if !candidates.contains(&candidate) {
                    candidates.push(candidate);
                }
            }
        }
        candidates
    }

    pub(crate) fn read_from_resource_world_detailed(
        &self,
        world: &mut crate::ResourceWorld<'_>,
        name: &str,
    ) -> Result<FileContent, WorldSearchError> {
        let name = Path::new(name);
        let requested = with_default_extension(name, "tex");
        let mut candidates = search_candidates(&self.user_area, &self.system_areas, &requested);
        if name.extension().is_some_and(|extension| extension != "tex") {
            for candidate in search_candidates(
                &self.user_area,
                &self.system_areas,
                &append_extension(name, "tex"),
            ) {
                if !candidates.contains(&candidate) {
                    candidates.push(candidate);
                }
            }
        }
        read_first_resource_detailed(world, candidates, InputDependencyAccess::RequiredRead)
    }

    pub(crate) fn read_probe_from_resource_world_detailed(
        &self,
        world: &mut crate::ResourceWorld<'_>,
        name: &str,
    ) -> Result<FileContent, WorldSearchError> {
        let name = Path::new(name);
        let requested = with_default_extension(name, "tex");
        let mut candidates = search_candidates(&self.user_area, &self.system_areas, &requested);
        if name.extension().is_some_and(|extension| extension != "tex") {
            for candidate in search_candidates(
                &self.user_area,
                &self.system_areas,
                &append_extension(name, "tex"),
            ) {
                if !candidates.contains(&candidate) {
                    candidates.push(candidate);
                }
            }
        }
        read_first_resource_detailed(world, candidates, InputDependencyAccess::AuthoritativeProbe)
    }

    pub(crate) fn read_exact_from_resource_world_detailed(
        &self,
        world: &mut crate::ResourceWorld<'_>,
        name: &str,
    ) -> Result<FileContent, WorldSearchError> {
        read_first_resource_detailed(
            world,
            search_candidates(&self.user_area, &self.system_areas, Path::new(name)),
            InputDependencyAccess::RequiredRead,
        )
    }

    pub(crate) fn source_role(&self, content: &FileContent) -> tex_command::SourceRole {
        if content.path().starts_with(&self.user_area) {
            if is_package_class_path(content.path()) {
                tex_command::SourceRole::ProjectPackageClass
            } else {
                tex_command::SourceRole::UserDocumentInclude
            }
        } else {
            tex_command::SourceRole::DistributionPackageClass
        }
    }

    pub(crate) fn read_restricted_pipe_from_resource_world_detailed(
        &self,
        world: &mut crate::ResourceWorld<'_>,
        name: &str,
    ) -> Option<Result<String, RestrictedPipeError>> {
        let command = name.trim();
        let requested = command.strip_prefix("|kpsewhich ")?;
        if requested.is_empty() || requested.chars().any(char::is_whitespace) {
            return Some(Err(RestrictedPipeError::Invalid(
                "restricted kpsewhich pipe requires one TeX filename".to_owned(),
            )));
        }
        Some(
            self.read_from_resource_world_detailed(world, requested)
                .map(|content| format!("{}\n", content.path().display()))
                .map_err(RestrictedPipeError::Search),
        )
    }
}

fn is_package_class_path(path: &Path) -> bool {
    path.extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|extension| matches!(extension, "sty" | "cls"))
}

impl TexFontSearchPath {
    #[must_use]
    pub fn new(
        user_area: impl Into<PathBuf>,
        system_areas: impl IntoIterator<Item = PathBuf>,
    ) -> Self {
        Self {
            user_area: user_area.into(),
            system_areas: system_areas.into_iter().collect(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn read_from_world_detailed(
        &self,
        world: &mut World,
        path: &Path,
    ) -> Result<FileContent, WorldSearchError> {
        let requested = with_default_extension(path, "tfm");
        read_first_world_detailed(
            world,
            font_candidates(&self.user_area, &self.system_areas, &requested),
        )
    }

    pub(crate) fn read_from_resource_world_detailed(
        &self,
        world: &mut crate::ResourceWorld<'_>,
        path: &Path,
    ) -> Result<FileContent, WorldSearchError> {
        let requested = with_default_extension(path, "tfm");
        read_first_resource_detailed(
            world,
            font_candidates(&self.user_area, &self.system_areas, &requested),
            InputDependencyAccess::RequiredRead,
        )
    }

    /// Resolves an output font program by its exact logical map name. Unlike
    /// metric lookup this never appends `.tfm`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn read_program_from_world_detailed(
        &self,
        world: &mut World,
        path: &Path,
    ) -> Result<FileContent, WorldSearchError> {
        let candidates = font_candidates(&self.user_area, &self.system_areas, path);
        read_first_world_detailed(world, candidates)
    }
}

fn read_first_resource_detailed(
    world: &mut crate::ResourceWorld<'_>,
    candidates: Vec<PathBuf>,
    access: InputDependencyAccess,
) -> Result<FileContent, WorldSearchError> {
    let mut failures = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        match world.read_file(&candidate) {
            Ok(content) => {
                if let Err(error) = world.record_input_dependency(
                    &candidate,
                    InputDependencyOutcome::Present(content.hash()),
                    access,
                ) {
                    return Err(WorldSearchError {
                        failures: vec![(candidate, error)],
                    });
                }
                return Ok(content);
            }
            Err(error) => {
                if error.io_error_kind() == Some(io::ErrorKind::NotFound)
                    && let Err(record_error) = world.record_input_dependency(
                        &candidate,
                        InputDependencyOutcome::Missing,
                        access,
                    )
                {
                    return Err(WorldSearchError {
                        failures: vec![(candidate, record_error)],
                    });
                }
                failures.push((candidate, error));
            }
        }
    }
    Err(WorldSearchError { failures })
}

fn with_default_extension(path: &Path, extension: &str) -> PathBuf {
    if path.extension().is_some() {
        return path.to_owned();
    }
    let mut path = path.to_owned();
    path.set_extension(extension);
    path
}

fn append_extension(path: &Path, extension: &str) -> PathBuf {
    let mut path = path.as_os_str().to_os_string();
    path.push(".");
    path.push(extension);
    path.into()
}

fn search_candidates(user_area: &Path, system_areas: &[PathBuf], requested: &Path) -> Vec<PathBuf> {
    if requested.is_absolute() {
        return vec![requested.to_owned()];
    }

    let user_path = user_area.join(requested);
    if has_explicit_area(requested) {
        return vec![user_path];
    }

    let mut candidates = Vec::with_capacity(1 + system_areas.len());
    candidates.push(user_path);
    for area in system_areas {
        let candidate = area.join(requested);
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }
    candidates
}

fn font_candidates(user_area: &Path, system_areas: &[PathBuf], requested: &Path) -> Vec<PathBuf> {
    if requested.is_absolute() || has_explicit_area(requested) {
        return vec![requested.to_owned()];
    }
    search_candidates(user_area, system_areas, requested)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn read_first_world_detailed(
    world: &mut World,
    candidates: Vec<PathBuf>,
) -> Result<FileContent, WorldSearchError> {
    let mut failures = Vec::with_capacity(candidates.len());
    for path in candidates {
        match world.read_file(&path) {
            Ok(content) => return Ok(content),
            Err(error) => failures.push((path, error)),
        }
    }
    Err(WorldSearchError { failures })
}

fn has_explicit_area(path: &Path) -> bool {
    path.parent()
        .is_some_and(|parent| !parent.as_os_str().is_empty())
}

#[cfg(test)]
mod tests;
