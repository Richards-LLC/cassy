# Brief: Commander shared buttons

## Single idea

Send leads; tools sit one tone behind it; danger announces itself through its label and a restrained wash until pressed.

## Hero form

A compact action strip: Raw output and Interrupt share the same optical centre, height and icon scale. When labels collapse, each becomes a true disc rather than a short, wide pill. The composer repeats that geometry at its larger size.

## Emotional register

Precise and calm. Medium-weight secondary labels, a smaller icon-to-label gap and a quiet edge on hover keep the controls readable without making every action look urgent. Primary labels retain their semibold emphasis.

## Distinctive move

Interrupt loses the permanent red ring. Its red label and pale danger wash stay recognisable next to Raw output; a deliberate press supplies the solid danger fill. Expanded tools retain a neutral edge, while a latched toggle uses the action edge.

## Deliberately omitted

No added shadow, lift, scale or theme-specific paint. Strata's radius, density, typography and surface customisation remain authoritative. Project cards, Raw output behaviour and live theme settings belong to separate work.

## System

The shared `.btn` owns spacing, foreground, fill, edge and state precedence. Default/small/large sizes remain 36/32/44px, composer controls 46px, and touch controls at least 44px. Secondary and quiet controls use medium weight; primary and destructive use semibold. Text can grow vertically: height is a minimum, with block padding instead of clipping.

| Variant | Rest | Hover | Pressed / expanded |
| --- | --- | --- | --- |
| Primary | Action fill and paired foreground | Small mix toward foreground | Stronger mix toward foreground |
| Secondary | Raised tone and ink | Hover tone and subtle edge | Active tone and strong edge |
| Quiet | Transparent and ink | Hover tone and subtle edge | Active tone and strong edge |
| Destructive | Danger tint and danger text | Danger tint and danger edge | Solid danger fill and paired foreground |
| Icon | Centred disc at its control size | Inherits semantic variant | Inherits semantic variant |

Disabled controls keep their legible dashed outline and cannot inherit interactive paint. Keyboard focus keeps a separate offset ring. Reduced motion removes shared-button transitions; forced colours use system button, disabled and focus colours.

## Critique

| Dimension | Score | Evidence |
| --- | --- | --- |
| Distinctiveness | 4 | The adjacent Raw output / Interrupt pair separates neutral tools from danger through tone, with a solid danger fill reserved for the press. |
| Fit | 4 | Existing Strata tokens drive every colour, radius, size and font; plain and Ember Vale captures retain their own appearance. |
| Hierarchy | 4 | Send keeps the primary fill and semibold label; secondary labels fall to medium weight and Interrupt loses its permanent ring. |
| Craft | 4 | Header glyphs share a 16px scale; collapsed controls are square, with intact labels in the wide header and phone menu. |
| Accessibility | 4 | The rendered state probe measured minimum plain-theme text contrast 4.64:1, visible 2px keyboard rings, unchanged disabled hover paint and zero clipped controls. Compact density with enlarged type retained 44px phone controls. |

Evidence lives in the task artifact directory: 24 same-view before/after pairs across desktop/phone, light/dark and plain/Ember Vale, plus wide labelled header pairs and hover/press/focus captures. The production Commands journey exercises phone and desktop menu keyboard navigation and focus return. The static safe-area fixture lacks the menu click handler in both baseline and treatment; that fixture failure is recorded separately, not counted as a pass. Expanded-state paint is probed through the ARIA attribute; this styling pass does not change application state handlers.

The initial extra danger-colour mixing reduced dark label contrast below 4.5:1. It was removed: the existing tested tint supplies rest and hover, while the edge supplies hover feedback. Commander is an interactive application; this pass adds no printable or JavaScript-independent surface.
