---
status: accepted
---

# Prefetch mostly in the direction of travel

A held arrow key moves about every 33 ms, while a screen-size decode of a 24 MP photo takes around 100 ms, so two images of lead (66 ms) are never enough. The prefetch window is the current image, three ahead in the direction of the last move and one behind, listed in that order of urgency: the same five images as the symmetric ±2 window it replaces, so memory budgets are unchanged.

## Considered options

- **A symmetric ±3 window.** Gives the same lead both ways, but seven screen-size frames of a 24 MP photo on a 5K display exceed the 512 MB frame cache.
- **Radius that follows key-repeat speed.** Better in theory, but adds timing state to a policy that is currently a pure function.

## Consequences

- Right after reversing, only the next image back is prepared; the window flips on that step. Images just passed are usually still cached.
