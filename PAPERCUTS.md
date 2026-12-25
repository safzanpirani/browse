# PAPERCUTS

Small, non-blocking frictions encountered by agents while working. Review this file periodically and sand them down.

## bae4d9 · 2026-12-25T09:30:14.312Z — omp — anthropic/claude-opus-5-6

- **Directory:** `/Users/safzan/Development/projects/browse`
- **About:** `browse`
- **Tags:** `fill`
- **Resolved:** 2026-12-25T10:04:52.575Z — fill, type and press look a selector up once more when the found field left the page before any key

browse fill on Wikipedia's search box (input[name=search]) fails with 'did not take focus': the page replaces the input when it gets the focus; the second fill works. In 0.5.1-omp.3 and upstream 5040a2d too. A locator could be resolved once more when nothing was typed and the element left the page.

