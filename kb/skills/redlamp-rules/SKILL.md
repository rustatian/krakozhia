---
name: redlamp-rules
description: Pedagogy, LaTeX/KaTeX CSP rules, citation clarity, and pixel-art game review rules for redlamp.me. Use when working in redlamp.me.
---

# redlamp.me Rules

- Derive every formula, rule, and identity starting with small numbers that a student can check by hand before showing the general form. Give the reason before the rule and never skip steps.
- In tutorials and editorials, start with simpler subtasks and concrete examples appropriate for the student's grade level before presenting the optimal solution.
- Use LaTeX with KaTeX for mathematical formulas. Load the renderer only on pages that contain formulas, and use `katex.render` (CSSOM styles) instead of `renderToString` to keep Content-Security-Policy compliance.
- When citing a chapter from a different lecture, include the full lecture title. Avoid relative phrases such as "the same lecture" when preceding text mentions multiple lectures.
- Preserve the established tone of an existing game when updating art or gameplay; follow the user's explicit direction on tone.
- Inspect pixel-art characters, animals, props, scenery, and Cyrillic lettering at play size and in enlarged animation crops against approved cast references. Keep hands, faces, silhouettes, and secondary assets at consistent detail.
- For sprite combat, inspect approach, contact, and recovery at play size so the player can see which enemy attacks and what makes contact on the damage frame.
