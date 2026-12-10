# Project Guidelines

This rule file contains branching, commit, PR, and task-finding conventions for the project.

- **Fix branch:** `ci-fix-<ISSUE_NUMBER>`
- **Feature branch:** `ci-feature-<ISSUE_NUMBER>-<short-slug>`
- **Bugfix branch:** `ci-fix-<ISSUE_NUMBER>`
- **Quick-fix branch:** `quick-fix/<short-slug>`
- **SonarCloud branch:** _(not configured)_
- **Commit format (fix):** `Fix #<ISSUE_NUMBER>: <brief description>`
- **Commit format (quick-fix):** `chore: <brief description>`
- **CI-fix branch:** `ci-issue-<ISSUE_NUMBER>`
- **Commit format (ci-issue):** `ci: <brief description>`
- **PR creation:** on request
- **Find-task source:** GitHub labels
- **Find-task beginner label:** `good first issue`
- **Find-task experienced label:** `help wanted`
- **Find-task intermediate:** _(none)_
- **Scope-too-large redirect:** create a GitHub issue before implementation

## Documentation PR checks

- Run `lychee` locally. Use the arguments in the [link-check workflow](../.github/workflows/lychee-links.yml).
- Compare API examples with the [OpenAPI snapshot](../crates/rhaf-api/openapi.json).
  Check the methods, paths, fields, and response codes in each example.

## Version

4172df65e39f202bf99e3bd94b25a7630ba205d0
