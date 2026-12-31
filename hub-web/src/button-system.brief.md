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
| Destructive | Danger tint and danger text | Slightly stronger tint and danger edge | Solid danger fill and paired foreground |
| Icon | Centred disc at its control size | Inherits semantic variant | Inherits semantic variant |

Disabled controls keep their legible dashed outline and cannot inherit interactive paint. Keyboard focus keeps a separate offset ring. Reduced motion removes shared-button transitions; forced colours use system button, disabled and focus colours.

## Critique

Pending final rendered evidence.
