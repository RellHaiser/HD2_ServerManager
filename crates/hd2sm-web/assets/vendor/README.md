# Vendored web assets

Third-party files served by the admin site, embedded in the binary. They are copied unmodified from the npm
packages below. The tarballs were checked against the registry's `dist.integrity` (sha512) before
extraction. Downloaded 2026-11-12 with the project owner's agreement (`docs/02-plan.md` §12.2, licence
hygiene).

| File | Package | Licence | SHA-256 |
|---|---|---|---|
| `htmx-2.0.11.min.js` | [htmx.org 2.0.11](https://registry.npmjs.org/htmx.org/-/htmx.org-2.0.11.tgz) `dist/htmx.min.js` | 0BSD (`htmx-LICENSE.txt`) | `d6fdc75f204e6bdefa99b69bf1e6d4ac69b8a364f77929f45c13476b4000f717` |
| `uPlot-1.6.32.iife.min.js` | [uplot 1.6.32](https://registry.npmjs.org/uplot/-/uplot-1.6.32.tgz) `dist/uPlot.iife.min.js` | MIT (`uPlot-LICENSE.txt`) | `19c8d4c6ad88929a79f4ae49d6f7161566dfd0ba3d15cc495e974f787eb78f1f` |
| `uPlot-1.6.32.min.css` | uplot 1.6.32 `dist/uPlot.min.css` | MIT | `df630c6a8d6f8eeaff264b50f73ce5b114f646ffd9a0bb74f049b0a00135fa04` |

Tarball integrity (sha512, as published):
- htmx.org-2.0.11.tgz: `Thx/WtpeOQqSrqBCw/A1cwGJGg4UrVa3+sW0GmrM3p4gJgO89ecH4qtbnyzDDWFvBTqjnIMCgELTNt636dtamA==`
- uplot-1.6.32.tgz: `KIMVnG68zvu5XXUbC4LQEPnhwOxBuLyW1AHtpm6IKTXImkbLgkMy+jabjLgSLMasNuGGzQm/ep3tOkyTxpiQIw==`

htmx runs with `allowEval: false`, `allowScriptTags: false` and `includeIndicatorStyles: false` (see
`templates/base.html`). Under the site's CSP (no inline script, no `eval`), `hx-on` attributes and `js:`
expressions therefore do nothing. The site's own behaviour is in `assets/admin.js`.

The licence texts are served at `/admin/assets/licenses.txt`. To update a package, download the new
tarball, check its integrity, copy the same files, change the version in the file names and in
`src/pages/assets.rs`, and update this table.
