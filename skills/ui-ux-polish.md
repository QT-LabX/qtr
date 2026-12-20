---
id: ui-ux-polish
description: UI/UX consistency, accessibility, responsive layout, and theme-preserving polish
default_phase: run
recommended_subagents: 2
---

# UI/UX Polish Skill Pack

Targeted visual, interaction, and accessibility refinement that preserves the repository's existing design system.

## Review & Implementation Checklist

1. **Theme & Token Consistency:**
   - Reuse existing color, spacing, typography, border, and surface tokens from the core theme.
   - Avoid introducing ad-hoc palettes or breaking visual parity across related screens.
2. **Complete UI States:**
   - Verify loading, empty, error, disabled, and confirmation states have clear, actionable copy.
   - Prevent double-submission on mutating actions and avoid silently swallowing errors.
3. **Accessibility & Responsive Layout:**
   - Check keyboard navigation, visible focus states, semantic labels, and contrast ratios.
   - Ensure layouts hold cleanly on both narrow/mobile and wide/desktop viewports without overflow or clipped controls.

## Rules

- Do not claim visual or real-device verification unless directly performed in the supported environment.
- Keep edits strictly inside `allowed_paths` and keep existing behavioral tests passing.
- Never use Sinhala Unicode script (`U+0D80-U+0DFF`); use plain English or Singlish (Latin letters).
