# Engine status dashboard

`page.html` is the source of the engine status dashboard: milestones and steps from
`docs/STATUS.md`, rendered frames, performance results and the last `fe ci` checks.

- `fe dashboard` exports the data (`test-results/dashboard/*.json`) and builds an offline copy,
  `test-results/dashboard/index.html`, that opens straight from disk. `fe dashboard --render` also
  renders new showcase frames on the local GPU.
- The offline copy wraps `page.html` with `local.js` (a small stand-in for the dashboard runtime:
  data, formulas and drawings), `local.css` (theme tokens, light and dark), `vendor/d3.v7.min.js`
  and the fonts in `fonts/`.
- The shared copy is a Claude dashboard artifact built from the same `page.html`, with
  `{{FONT_NEXT}}` and `{{FONT_MONO}}` replaced by the uploaded font URLs and the JSON files attached
  as its datasets. Change the page here first, then publish it.

Design rules: plain report layout, theme colors with high contrast, one spacing scale, no gradients,
glass, motion, badges or emoji; status as words with a small dot. Type is Atkinson Hyperlegible
Next and Mono (distinct 0/O and 1/l/I for a page of numbers).

Opening `page.html` directly shows only its static text and a note: it has no data or runtime. Run `fe dashboard` and open `test-results/dashboard/index.html`.
