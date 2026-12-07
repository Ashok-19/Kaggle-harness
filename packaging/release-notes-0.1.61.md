## 0.1.61

**Adapter competitions: one predict over the holdout and the test together.** 0.1.60 caught a submission predicted by cheaper code than the holdout, through timing. Now, where it's safe, the kit makes that impossible. In full mode it calls `predict` once over the holdout and test units mixed together, then splits the predictions by position. A slowdown or a time-budget fallback then hits both sets alike, so the holdout score describes the submission.

- **When it merges.** Either the adapter defines the new optional `merge_inputs` hook, or the inputs are DataFrames with a unit column whose sorted unique values are exactly the units on both sides. The merged input is then sorted by that column. The kit never guesses a unit order.
- **A probe first.** 40 holdout units are predicted as two halves separately, then merged. The merge runs only if at least 90% of units agree. A wrong unit order, or a `predict` that depends on the batch (normalisation, kNN within it), disagrees, and the kit keeps two calls.
- **When it doesn't merge, it keeps two calls, test first, with the 0.1.60 timing check.** That covers:
  - holdout and test sharing unit ids;
  - units that would sit in separate blocks instead of mixing;
  - no hook and no unit column;
  - a failed probe.
- **The card's `predict_passes`** says which way a run went and why. An event records it too.
- **Tabular competitions** keep 0.1.60's test-first passes and timing check. Merging tabular inputs isn't safe in general, because of column and dtype differences and row-order features.
- **Exact-objective competitions** have no holdout, so this doesn't apply.
- The adapter template documents `merge_inputs` and `subset_holdout`.

**Workers can use any public input you allowed, without a re-dispatch.** Before, the lint rejected every `/kaggle/input` path unless the idea came from a public notebook whose inputs were attached. Workers kept ending blocked on datasets you had already allowed, such as an external library or a wheel.
- The brief now lists **ALLOWED PUBLIC INPUTS**: every source on the competition's allowed list that isn't attached yet, with its mount paths.
- `experiment_submit` takes `inputs` (e.g. `"dataset:owner/slug"`). Each one on the allowed list is attached to the experiment's smoke, full and package kernels, and the lint accepts its paths. Children and reruns inherit it, and the leak guard scans it like any other input.
- Anything not on the allowed list is refused, and the reply gives the list. Only you can allow new sources.
- The lint's message now says how to read an allowed input.

**UI fixes.**
- Live tab: the header lines no longer run under the Run panel. The panel is opaque, and the "Now:" line is one line, with the full text in a tooltip.
- Tooltips: one per hover target. The sidebar usage meters, competition rows, idea priority buttons and operation rows no longer open two at once, and the tooltip widget itself blocks nesting.
- Drawers (experiment, Activity, Inspect prompt) and open menus no longer let hover and clicks through to the screen behind.
- The chart's hover tooltip, and the transcript's Copy button and "N new" pill, are no longer drawn under other content.
- Long names no longer push off the title bar's window buttons, the experiment drawer's buttons, the overview chevron or the role picker's turns column.
- Settings help no longer spills into the next row.
- Activity sheet worker rows fit the sheet.
- The command palette shortens long titles.
- The trajectories graph no longer jumps on hover.
- The table's cell tooltip fits multi-line text.
