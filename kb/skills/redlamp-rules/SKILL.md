---
name: redlamp-rules
description: Audience, informal Russian, unified architecture, zero-regex content, pedagogy, LaTeX/KaTeX CSP, citation clarity, and pixel-art game rules for redlamp.me. Use when working in redlamp.me.
---

# redlamp.me Rules

- Treat redlamp.me as a private two-user learning site (father and 10th-grade son) on desktop browsers only. Do not add Safari/iOS compatibility shims, zero-downtime multi-deploy database migrations, or production soak deferrals.
- Use informal Russian (ты) across all content, lessons, quizzes, editorials, statements, glossary entries, UI copy, API responses, and AI prompts. Keep the father role strictly read-only observability with no comment notes, homework, or fines, and keep the AI Tutor private to the student.
- Keep the unified stack intact: Node.js 26, pinned pnpm, TypeScript 7 only with Oxlint, Fedora 45 containers, stateless Python 3.14 redlamp-runner with zero browser WASM, a single zero-iframe zero-data-URI Vite + React SPA, and zero-regex typed content (JSON, starter.py, remark-directive Markdown, and Python stress generators).
- Derive every formula, rule, and identity starting with small numbers that a student can check by hand before showing the general form. Give the reason before the rule and never skip steps.
- In tutorials and editorials, start with simpler subtasks and concrete examples appropriate for the student's grade level before presenting the optimal solution.
- Use LaTeX with KaTeX for mathematical formulas. Load the renderer only on pages that contain formulas, and use `katex.render` (CSSOM styles) instead of `renderToString` to keep Content-Security-Policy compliance.
- When citing a chapter from a different lecture, include the full lecture title. Avoid relative phrases such as "the same lecture" when preceding text mentions multiple lectures.
- Preserve the established tone of an existing game when updating art or gameplay; follow the user's explicit direction on tone.
- Inspect pixel-art characters, animals, props, scenery, and Cyrillic lettering at play size and in enlarged animation crops against approved cast references. Keep hands, faces, silhouettes, and secondary assets at consistent detail.
- For sprite combat, inspect approach, contact, and recovery at play size so the player can see which enemy attacks and what makes contact on the damage frame.
