### Fixed — Task close

- **A delivery that landed inside a batch can close** — Was: a member of a walked batch was refused because its own solo review never landed, and its rebuilt `hub-web/dist` chunk files counted as dropped content that a reviewed-drop could not cover; staging `merged_into` on an already-landed batch was refused too. Now: a batch receipt that binds the member's tip stands as its landing proof, regenerated build output is not measured as dropped beside real source, and an already-landed batch can be staged. A dropped source change is still refused.
