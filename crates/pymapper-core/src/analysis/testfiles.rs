//! Test-code detection, for `analysis.include-tests-in-metrics`.
//!
//! By default the metric analyses (hotspot PM1xx, coupling PM2xx, duplication PM5xx) skip test
//! code: long test functions, many-method test classes and copy-pasted test setup are normal
//! and drown the findings about production code. Cycles / contracts (PM3xx) still apply to
//! tests. Dead code (PM4xx) includes them unless production-only review was requested.
//!
//! Match test directories in both the dotted module and the project-relative path.
//! This covers a test directory above a nested import root while leaving a checkout
//! under `~/tests/` alone. Test file names also catch non-importable scripts.
//! Cost: one pass over the file table, one bool per file when exclusions are enabled.

use std::os::unix::ffi::OsStrExt;

use crate::index::{FileId, Index};

fn test_directory(name: &[u8]) -> bool {
    matches!(name, b"tests" | b"test" | b"testing" | b"_tests" | b"_testing" | b"integration_tests" | b"integration-tests")
}

pub(crate) fn in_test_directory(relative: &[u8]) -> bool {
    relative.split(|&b| b == b'/').any(test_directory)
}

/// Whether a dotted module name names test code (see the module docs).
pub fn is_test_module(module: &[u8]) -> bool {
    if module.is_empty() {
        return false;
    }
    let mut last: &[u8] = &[];
    for part in module.split(|&b| b == b'.') {
        if test_directory(part) {
            return true;
        }
        last = part;
    }
    is_test_stem(last)
}

pub(crate) fn integration_test(name: &[u8]) -> bool {
    name.starts_with(b"integrate_test_") || name.starts_with(b"integration_test_")
}

fn is_test_stem(stem: &[u8]) -> bool {
    stem.starts_with(b"test_") || stem.ends_with(b"_test") || stem == b"conftest" || integration_test(stem)
}

/// Test configurations use the same project-relative directories and file stems as Python.
pub(crate) fn is_test_config(relative: &[u8]) -> bool {
    let mut parts = relative.rsplit(|&b| b == b'/');
    let file = parts.next().unwrap_or_default();
    let stem = file.iter().rposition(|&c| c == b'.').map_or(file, |end| &file[..end]);
    test_directory(stem) || is_test_stem(stem) || file == b"pytest.ini" || parts.any(test_directory)
}

/// Whether a Python source or stub has a test file name.
pub fn is_test_file_name(path: &[u8]) -> bool {
    let name = match path.iter().rposition(|&b| b == b'/') {
        Some(i) => &path[i + 1..],
        None => path,
    };
    let stem = name.strip_suffix(b".py").or_else(|| name.strip_suffix(b".pyi"));
    stem.is_some_and(is_test_stem)
}

/// Whether file `f` of `ix` is test code.
pub fn is_test_file(ix: &Index, f: FileId) -> bool {
    is_test_module(ix.str(ix.file_module(f))) || is_test_file_name(ix.file_path(f).as_os_str().as_bytes())
        || ix.project_path(f).is_some_and(in_test_directory)
}

/// Skipped test files for a pass. Empty when `include_tests` is on.
pub fn excluded_files(ix: &Index, include_tests: bool) -> Vec<bool> {
    if include_tests {
        return Vec::new();
    }
    (0..ix.file_count()).map(|f| is_test_file(ix, f)).collect()
}

/// Whether `excluded` (from [`excluded_files`]) excludes file `f`.
#[inline]
pub fn is_excluded(excluded: &[bool], f: FileId) -> bool {
    excluded.get(f as usize).copied().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_names() {
        for m in [
            "tests",
            "tests.test_x",
            "pkg.tests",
            "pkg.tests.util",
            "pkg.sub.test.deep.helpers",
            "pkg.testing",
            "pkg.testing.fixtures",
            "pandas._testing",
            "pandas._testing.asserters",
            "pkg._tests",
            "pkg._tests.helpers",
            "integration_tests.testcase",
            "service.integration-tests.upload",
            "service.integrate_test_upload",
            "test_x",
            "pkg.test_x",
            "pkg.x_test",
            "conftest",
            "pkg.sub.conftest",
        ] {
            assert!(is_test_module(m.as_bytes()), "{m}");
        }
        for m in [
            "", "pkg", "pkg.latest", "pkg.contest", "pkg.testx", "pkg.attest", "pkg.tests_helpers",
            "pkg.__testing", "pkg.testing_", "pkg._testing_utils", "testament.x",
            "integration_tests_utils.upload", "integration.testcase",
        ] {
            assert!(!is_test_module(m.as_bytes()), "{m}");
        }
    }

    #[test]
    fn file_names() {
        for p in ["/a/b/test_x.py", "test_x.py", "/a/x_test.py", "/a/conftest.py", "/a/test_x.pyi"] {
            assert!(is_test_file_name(p.as_bytes()), "{p}");
        }
        // Directories are matched through module names, never through paths (a checkout
        // under `~/tests/` is not test code).
        for p in ["/home/u/tests/proj/app.py", "/a/contest.py", "/a/test_x.txt", "/a/test_x.py/b.py", "/a/test.py"] {
            assert!(!is_test_file_name(p.as_bytes()), "{p}");
        }
    }
}
