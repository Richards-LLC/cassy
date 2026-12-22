## This delivery was already rejected: judge the approach

`review.earlier_reviews` holds each earlier rejection and `repair`, what the delivery changed after it. When the idea underneath is wrong, repairing its findings one by one never ends. So answer two questions, in any review mode, over the whole delivery and not only the last repair:

1. **Does the approach stand?** Name in one sentence the idea the versions share: the mechanism itself, not its latest form. Test that idea, not the code. For each rejected failure, did the repair remove its cause, or move it somewhere else? Can any version of the idea avoid this kind of failure without adding still more machinery to protect it? The approach stands when the idea is sound and only slips remain. It doesn't stand when the failures come from the idea.
2. **What is the simplest version that meets the task's goal without the rejected risk?** Start from the code before this delivery and add as little as you can. Removing the mechanism is a valid answer. When an acceptance criterion or a decision asks for the rejected mechanism, name it and say what it should ask for instead; the supervisor decides.

A supervisor decision or a criterion that chose the approach does not settle these two questions, though it still binds everything else you judge. The answers add no blocker: "What can reject" is unchanged.

A rejection adds `approach` to its JSON object: `{"stands": true or false, "why": "<the shared idea and what decided it>", "simplest": "<the simplest safe version>"}`. Cassy refuses a rejection that lacks one and names what is missing.
