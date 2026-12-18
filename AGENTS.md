# mocraft agent rules

## Clean room
- Write original code, tests, and assets only.
- Never copy source code, decompiled output, strings, icons, fonts, brushes, data files, hashes, byte offsets, or reverse-engineering notes from another product.
- Do not reference or mention any unrelated product, project, or its reverse-engineering work in this repository.
- Dependencies must be public and permissively licensed; add one only for a concrete need.

## Repository shape
- Keep repository metadata empty: no description, no README, no marketing or design essays.
- Keep documentation in code comments, small crate docs, and tests.
- Do not add generated files, build output, binaries, caches, or secrets.

## Build and verification
- This project compiles and tests in GitHub Actions only. Do not run `cargo build`, `cargo check`, `cargo test`, `cargo clippy`, or app builds locally.
- Formatting-only commands (`cargo fmt`, `rustfmt`) and syntax checks (`node --check`, `bash -n`) are allowed.
- GitHub Actions is the source of truth. Push a branch and watch CI; fix failures from CI logs.
- Never use `unsafe` in Rust (workspace lint forbids it).
- Non-trivial logic ships with a small deterministic unit test.

## Ponytail discipline (full)
- Make the smallest complete change that solves the task; finish every part it touches, including callers, tests, and fixtures.
- Prefer the standard library and platform features. Use an already-needed dependency instead of writing a wrapper; never add a dependency for a few lines.
- No unrequested abstractions, traits, factories, config, options, or boilerplate "for later". Deletion over addition.
- Keep the structure and conventions already in the codebase. Comment only the "why" the code cannot show, in one line.
- Bug fix: find every caller, fix the root cause once in shared code.
- Never simplify away validation at trust boundaries, error handling that prevents data loss, security, accessibility, or anything explicitly requested.
- A known limitation gets a `shortcut: <limit>, <when to upgrade>` comment.

## Impeccable UI craft
- Any UI work is an Operate surface: clarity, hierarchy, and real usage first.
- Use coherent CSS custom-property tokens; intentional typography, spacing rhythm, and a restrained palette; no generic template look, purple gradients, or emoji chrome.
- Every control needs a visible focus state, an accessible label, keyboard operation, and real hover/active/disabled states.
- Implement real empty, loading, and error states; respect `prefers-reduced-motion`.
- Verify the rendered UI when a headless browser is available; otherwise state what was not visually verified.
- Original icons/SVG only; no external network, CDN fonts, or third-party assets.

## Commits
- One focused commit or small series per task. Use clear imperative subject lines.
- Never commit secrets, credentials, personal data, or `target/`.
