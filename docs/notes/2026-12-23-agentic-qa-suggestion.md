# Agentic QA: suggestion and research

December 23, 2026. Untracked on purpose. Nothing here has been built or tried yet.

How to read the labels:

- **[ours]**: read in our own files or task database this morning.
- **[whole]**: I had the full text of the page.
- **[part]**: I had only the first 15,000 characters or so.
- **[excerpt]**: I had only the excerpts the search returned. I did not open the page or paper.
- **[opinion]**: my judgement. No source.

Every quotation from the web was compared by script with the text I saved. The appendix lists every search and every result.

## The short version

1. Keep it outside Cassy's merge path, as a small separate tool that takes any project's address. **[opinion]**
2. Don't start from zero. Most of the parts exist in gabber, and gabber has already shown which part works: **people-style review of the screenshots, by someone who didn't take them, against written design rules**.
3. Add the one part nobody here has: a ruler, plain code that measures text sizes and alignment.
4. Show a person five findings at most per run. Nothing becomes a ticket without a yes.
5. Try it on gabber first, with mistakes planted on purpose, so we learn what it misses and not only what it finds.

## What we already tried

### September 21, gabber: the "user-eye" run [ours]

This is almost exactly what I proposed to you at 7:35 this morning as if it were new. It had explorers that judge like a user, a verifier that repeats each finding, and a page with Approve, Deny and Later.

| Step | Count |
|---|---|
| Raw findings | 577 |
| After merging repeats | 402 |
| Posted to you and Ben as vetted | 10 |

The 402 were 33 "blocks me", 212 "confuses", 146 "looks wrong" and 11 nits.

What went wrong, from the task notes:

- **Old test data.** You caught the first false finding yourself. Four findings came from a stale test account.
- **Checking that a button exists instead of clicking it.** Of 19 click findings, 12 did not happen again under a real click.
- **The verifier had its own bugs.** It sometimes landed on a sign-in error and still counted the attempt.
- **The ugly ones came last.** The run checked "blocks me" and broken controls first. I found no record that the 146 "looks wrong" groups were ever checked.
- **No answers recorded.** When the task for reading your reactions closed on October 2, its proof still said the reaction rows were waiting for a real reaction. I did not look in Slack for later ones.

So 10 out of 577 is not an accuracy figure. Most of the 402 were never checked.

### November 18, gabber: the walker [ours]

`scripts/qa/walker.mjs` plays a customer from a card. There are three cards: a normal creator, one who changes their mind, and one who is vague ("idk you pick"). Each has a goal, habits, patience in seconds, a device and a spending limit. Code checks the facts, for example that one draft is charged once. A separate reviewer who did not drive the walk then gives a customer verdict: liked, friction or stuck.

I found two walks recorded as passing. I could not find the reviewers' verdict files, so I don't know how good that part was. The newest task I found that mentions the walker is from November 23.

### November 24, gabber: looking at the screenshots [ours]

Reviewers went through 161 screenshots that ordinary staging walks had already taken, and compared them with `DESIGN.md`. They reviewed 154 and filed 19 tasks: 2 things broken and 18 ugly on the main journey. The report says:

> The functional walks passed over all of these.

Findings included 12px text on a phone, a status row that wraps because of one pixel, a button label that fell out of its button, and a 75px hole in the first screen after signup. Of the 19 tasks, 17 are closed and 2 were cancelled. I read the closing reason on six of the closed ones, and all six describe a fix.

This is the closest thing we have to what you asked for, and it worked.

### Cassy itself [ours]

- November 10: one worker walked 33 Commander screens at two sizes, took 69 screenshots and filed 16 ranked findings.
- Reviews of code changes created 428 leftover "improvements" tasks. 337 were cancelled, 89 closed and 2 are open. That is the flood of nits you remember. It came from code review, not from anyone using the product.
- Across the project boards on this machine, 3,514 of 28,633 task titles contain the letters "QA", about 1 in 8.

### What our automatic checker can't see [ours]

Gabber's and Cassy's `visual-qa.mjs` check contrast, clipping, overlap and overflow. In both, I searched the code for font size and alignment. Font size is used only to pick the contrast limit and to estimate text width. I found no check that compares font sizes with each other, and none for alignment.

## What the field does

### Finding bugs by exploring

- A research benchmark from November 26, 2026 planted 95 defects in 20 web apps. The agents found between 6.3% and 72.6%. The best was Claude Code with Opus 5.5. The same model in a simpler setup found 42.1%, so the setup matters as much as the model. The authors did not measure false alarms. [GUITAR-Bench](https://arxiv.org/abs/2611.35635) **[excerpt]**
- A vendor's own test, on 1,396 known bugs in four open-source apps with a 60-minute limit, gave very different numbers: 19.3% for the vendor's agent, 6.2% for Codex and 4.2% for Claude Code. [Momentic](https://news.ycombinator.com/item?id=50339913) **[part]**
- These two can't be compared directly. The apps, the bugs and the time limits differ. This morning I gave you only the 4%, which was misleading.
- Agents busy with a goal tend to work around a defect and not report it. The paper describes agents that "prioritize task completion over reporting anomalies". It tested Android apps. [GUITester](https://aclanthology.org/2026.findings-acl.946.pdf) **[part]**

### Seeing that something is too big or crooked

- Ten models on 4,759 Chinese-language screens: for exact edges, "performance is near random". [UI-Lens](https://openaccess.thecvf.com/content/CVPR2026/html/Xiang_UI-Lens_Assessing_General_MLLMs_Potential_to_Automate_UI_Display_Quality_CVPR_2026_paper.html) **[excerpt]**
- Thirteen models were shown two versions of a page with one style changed. The best one found 40.7% of the changes. For font size alone, no model in the table found more than 52%. [DiffSpot](https://arxiv.org/abs/2605.29615) **[excerpt]**
- An older study with GPT-4 found it reports misalignment that isn't there: recall 0.94, precision 0.33. [Prompting study](https://doi.org/10.1145/3746058.3758415) **[excerpt]**
- The answer in the field is to measure in the browser. Several small open-source tools do that, for example [snug](https://github.com/creynir/snug/blob/main/README.md), [Boxy](https://luptonm.github.io/boxy/) and [design-ruler](https://github.com/Fzhiyu1/design-ruler). Snug lists uneven gaps between neighbours among its checks and claims 95% recall on 99 mockups. That is its own claim. I have not run any of them. **[excerpt]**

### Judging taste

- Anthropic separates the maker from the judge and gives the judge written criteria plus scored examples: "does this follow our principles for good design?" is easier to answer than "Is this design beautiful?". [Harness design](https://www.anthropic.com/research/harness-design-long-running-apps) **[part]**
- An older model, GPT-4o, found only 21.2% of the usability issues that human experts had found in the same system. [INTERACT 2025](https://dl.acm.org/doi/10.1007/978-3-032-05005-2_20) **[excerpt]**

### "I feel stuck"

- PostHog's guide for its recording scanner says to look for behaviour, not feelings: "Confusion isn't observable; rage clicks, repeated retries, and dead-end navigation are." [Creating scanners](https://posthog.com/docs/replay-vision/creating-scanners) **[excerpt]**
- It watches recordings of real users. In its first two weeks at PostHog it read about 3,400 sessions and raised about 1,850 signals. They say themselves that they don't know if half is the right number. [PostHog blog](https://posthog.com/blog/session-replays-opening-pull-requests) **[excerpt]**
- Research on simulated users disagrees. One study of 10 people and their AI twins found 92% overlap in themes ([Looma.ai](https://dl.acm.org/doi/full/10.1145/3788149.3788233)). Another calls simulated users "unsuitable for discovering new usability issues or unexpected user needs" ([Synthetic users](https://dl.acm.org/doi/full/10.1145/3745900.3746108)). **[excerpt]**

### False alarms

- One team checked its agent's 23 findings by hand: 8 real, 9 wrong, 6 they couldn't check. "The agent was strongest where the app contradicts itself, and weakest where it had to guess what the business wants." [TestOptim](https://dev.to/testoptim-ai/289-tests-23-bugs-8-real-what-we-learned-checking-every-finding-our-ai-testing-agent-made-1po2) **[whole]**
- Another had 6 findings: 2 real, 2 false, and 2 where the app had correctly refused. Their rule: "an LLM in a QA agent should never be allowed to decide a question that plain code can observe directly". [Prufa](https://prufa.dev/blog/engineering/ai-testing-false-positives/) **[excerpt]**
- A third made the tester repeat the failure before filing it: "This helped more than the separate verification step did." [Beazley](https://beazley.org/p/verifying-ai-written-code/) **[whole]**
- A useful rule for repeats: "Two findings are duplicates if fixing one fixes the other." [Anthropic triage guide](https://github.com/anthropics/defending-code-reference-harness/blob/main/docs/triage.md) **[excerpt]**

### Blocking merges, and different projects

- QA.tech, a vendor, warns: "Pipe unreviewed exploratory findings straight into a merge gate and you will be switching it off inside two weeks." [QA.tech](https://qa.tech/blog/automated-exploratory-testing) **[excerpt]**
- For different projects, TestOptim keeps the agent's understanding of the app "in a knowledge base that people can read and edit". They added it after the agent invented a discount rule and then tested its own invention. **[whole]**

I found nobody who claims to have solved human-like visual and usability QA for any project.

## The suggestion

Everything in this section is **[opinion]**, built on the evidence above.

| Part | What it does | Where it comes from |
|---|---|---|
| **Project page** | One page per project: who uses it, 3 to 5 goals, what must never go wrong, what is odd on purpose, its design rules, test accounts | New. An agent drafts it, a person corrects it |
| **Walker** | Has a goal and patience, sees only the screen, may give up and say where | Gabber's cards and walker, with the gabber-only parts taken out |
| **Ruler** | Measures every screen: text that is a different size from its siblings, edges that nearly line up, uneven gaps, things that jump | New. Try snug before writing our own |
| **Eyes** | Someone who didn't drive looks at every screenshot against the design rules, with the ruler's numbers beside it | November 24's method |
| **Proof** | Repeats each finding in a fresh session with fresh data and real clicks. Code decides whatever code can check | September's verifier, with its lessons |
| **You** | Five findings at most, each with a picture or clip. Yes, no or later | September's review page |

After your answer:

- **Yes** makes one ticket on that project's board.
- **No** goes on the project page as "odd on purpose", with your reason, so it isn't raised again.
- Everything that missed the top five stays in the run's own report. It never reaches a board.

**How "stuck" is decided:** by behaviour. The same control tried again, going back and forth, a click that changes nothing, or running out of patience.

**How it handles different projects:** the page holds goals, never steps. Without design rules, the ruler can still compare the app with itself. For example, if every heading is 24px and one is 40px, that is worth a look.

**Separate or inside Cassy:** separate, run on its own schedule against staging. Cassy only receives approved tickets. An earlier plan to make QA a release gate was cancelled on October 27 because release speed comes first, and I agree with that.

### The trial

1. Gabber staging, one normal customer on a phone, fresh test data. You get five findings at most.
2. A private copy with planted mistakes: a font 8 sizes too big, a crooked row, a cut-off label, a dead button and a screen with no next step. We count what it misses.
3. If that works, a second and very different project, using only its page. That tests whether one tool can serve them all.

What to measure:

- your yes rate: yes divided by yes plus no, the same measure you set in September
- planted mistakes found
- your minutes per run
- cost and time per run

I would stop if you say no to more than two of the five in two runs in a row, or if it misses both the font and the crooked row.

### Later, if the trial works

PostHog's scanner on real gabber sessions could show where real people get stuck. Gabber's November plan says recording is on and not used for QA. I did not check that in PostHog. Recordings are customer data, so that needs your yes first.

## What I don't know

- What a run costs and how long it takes. I have no measurement.
- Whether September's code still runs. Its branch still exists, and I haven't tried it.
- How noisy the ruler would be on a real app, where some odd sizes are deliberate.
- How well this works on phone apps. They need different tools to drive them, and I didn't research those.
- Whether any paid product does this well on our apps. I tried none.

## What I got wrong this morning

| What I said | What is true |
|---|---|
| I read 5 of the pages in full | 2 in full. 3 were cut off at about 15,000 characters |
| Ours "follows a checklist" | Wrong for gabber, which has the persona walker |
| Presented walker, judge and yes/no page as a new design | Gabber built most of it in September |
| "No person uses an app that way", about gabber's journey file | I judged it by its line count, without reading how it is used |
| Claude Code found 4% of known bugs | One vendor's test. A research benchmark says 72.6%, under different conditions |
| Models are bad at judging alignment, citing one study | That study used GPT-4. The two newer studies above support the point better |

## What I read, and how much

**Gabber, this morning:** the QA section of `CLAUDE.md`, `docs/qa/customer-review.md`, the three persona cards, the top of `docs/qa/defect-classes.md`, parts of the `gabber-qa` skill, about 130 of the walker's 1,030 lines, searches through `visual-qa.mjs`, and the notes on the September and November QA tasks. In gabber-docs: most of the summary and findings table of the November 24 review, and parts of the September 21 plan, the October 1 analysis and the November 18 plan.

**Not read:** most of the 429 bug-family files, the 93 journeys one by one, the AI answer evaluations, and most staging walk ledgers.

**Task records behind the numbers:**

| Subject | Tasks |
|---|---|
| September run (gabber) | cas-bff3, cas-27c41, cas-5b81, cas-2969 |
| Walker (gabber) | cas-d4c2, cas-37d5 |
| November 24 review (gabber) | `gabber-docs/reports/2026-11-24-walk-visual-review/VISUAL-REVIEW.md` |
| Commander walk (cassy) | cas-7e62 |
| Cancelled release gate (cassy) | cas-7789 |

**Web:** 18 Exa searches this morning, then 5 pages fetched. The September and November gabber plans cite their own research, which was done in earlier sessions. I did not redo it and don't count it as mine.

## Appendix: every search and every result

Generated by script from the saved search output in `/mnt/rewind/cas/scratch/qa-research/`.
Being listed here means the search returned it. It does not mean I read it.

### Pages fetched

- https://dev.to/testoptim-ai/289-tests-23-bugs-8-real-what-we-learned-checking-every-finding-our-ai-testing-agent-made-1po2 (whole, 11,332 characters saved)
- https://beazley.org/p/verifying-ai-written-code/ (whole, 12,074 characters saved)
- https://www.anthropic.com/research/harness-design-long-running-apps (cut off, 15,160 characters saved)
- https://aclanthology.org/2026.findings-acl.946.pdf (cut off, 15,251 characters saved)
- https://news.ycombinator.com/item?id=50339913 (cut off, 15,175 characters saved)

### agentic exploratory QA testing AI agent finds UX and visual bugs like a human tester

- GUITester: Enabling GUI Agents for Exploratory Defect Discovery: https://aclanthology.org/2026.findings-acl.946.pdf
- Agentic UI Testing : Automated Exploratory Testing of Web Applications Using LLM Agents: https://theseus.fi/handle/11111/412971
- Automated Testing of the GUI of a Real-Life Engineering Software using Large Language Models: https://arxiv.org/html/2505.17839v1
- AI Agents for Web Testing: A Case Study in the Wild: https://arxiv.org/abs/2509.05197
- OpenFlo: Automated UX Evaluation via Simulated Human Web Interaction with GUI Grounding: https://arxiv.org/html/2604.09581v1
- GUITestScape: Towards Open-set Evaluation on Exploratory GUI Testing: https://arxiv.org/abs/2605.29532
- SpecOps: A Fully Automated AI Agent Testing Framework in Real-World GUI Environments: https://arxiv.org/abs/2603.10268

### vision language model detect UI visual design defects misalignment font size benchmark

- Can LLMs Detect Display Issues? Uncovering the Impact of Prompting Techniques: https://doi.org/10.1145/3746058.3758415
- UI-Lens: Assessing General MLLMs' Potential to Automate UI Display Quality Assurance: https://openaccess.thecvf.com/content/CVPR2026/html/Xiang_UI-Lens_Assessing_General_MLLMs_Potential_to_Automate_UI_Display_Quality_CVPR_2026_paper.html
- Minuku: Detecting Diverse Display Issues in Mobile Apps with Small-scale Dataset: https://doi.org/10.1109/ase63991.2025.00270
- Exploring the Capabilities of Vision-Language Models to Detect Visual Bugs in HTML5 Applications: https://arxiv.org/abs/2501.09236
- DiffSpot: Can VLMs Spot Fine-Grained Visual Differences in Web Interfaces?: https://arxiv.org/abs/2605.29615
- Critique-before-Code: A Rubric-Grounded Multimodal Agent for Teaching Visual Hierarchy and Usability in UI/UX Design: https://journal.stekom.ac.id/index.php/ijgd/article/download/4700/2724/17469
- UIClip: A Data-driven Model for Assessing User Interface Design: https://arxiv.org/abs/2404.12500

### synthetic users LLM persona usability testing web agent simulated user friction UXAgent

- UXAgent: An LLM Agent-Based Usability Testing Framework for Web Design | Proceedings of the Extended Abstracts of the CHI Conference on Huma: https://dl.acm.org/doi/full/10.1145/3706599.3719729
- UXAgent: A System for Simulating Usability Testing of Web Design with LLM Agents: https://yuxuan.lu/files/talks/uxagent/uxagent.pdf
- UXAgent: An LLM-agent-based usability testing framework for web design - Amazon Science: https://www.amazon.science/publications/uxagent-an-llm-agent-based-usability-testing-framework-for-web-design
- UXAgent: A System for Simulating Usability Testing of Web Design with LLM Agents: https://uxagent.hailab.io/
- Towards Simulating User Behavior for Automating Usability Tests by Employing Large Language Models: https://doi.org/10.24251/hicss.2026.531
- UXAgent: An LLM-Agent-Based Usability Testing Framework for Web Design: https://arxiv.org/html/2502.12561v3
- UXAgent: A System for Simulating Usability Testing of Web Design with LLM Agents: https://arxiv.org/html/2504.09407

### AI QA agent false positives noise triage dedupe findings validation engineering blog

- AI testing false positives: 4 of our 6 findings were wrong: https://prufa.dev/blog/engineering/ai-testing-false-positives/
- When a Test Fails: Solving Automated Triage — Outpost: https://outpost.ranger.net/post/when-a-test-fails-solving-automated-triage/
- De-Duplicating Security Findings at Scale | XBOW: https://xbow.com/blog/how-xbow-deduplicates-findings
- docs/triage.md: https://github.com/anthropics/defending-code-reference-harness/blob/main/docs/triage.md
- Multi-Agent Adversarial Code Review: What We Built, What Works, and What the Research Says | Multi-Agent Adversarial Code Review: https://gaurav-yadav.github.io/adversarial-ai-review/
- How to Build an Agent QA Loop That Files Its Own GitHub Issues: https://rogerstringer.com/blog/agent-qa-loop-github-issues
- Beyond regex: Harvesting security logic with LLMs | Red Hat Developer: https://developers.redhat.com/articles/2026/06/24/harvesting-security-logic-llm

### autonomous exploratory QA agent product comparison Propolis Momentic Ranger QA Wolf Spur

- AI QA Agents Compared | Ry Walker Research | Ry Walker: https://rywalker.com/research/ai-qa-agents
- Automated Exploratory Testing: 5 Exploratory Agents Compared (2026) | QA.tech: https://qa.tech/blog/automated-exploratory-testing
- Ranger vs. Spur QA: https://www.ranger.net/post/ranger-vs-spur-qa
- The Best Ranger Alternatives For Agentic QA Teams: https://momentic.ai/blog/best-ranger-alternatives-for-agentic-qa
- QA Wolf vs Spur (2026): Pricing, Features & Which to Choose | QAShift: https://qashifthq.com/compare/qa-wolf-vs-spur
- 17 Best Agentic AI Testing Tools for QA Teams in 2027: https://www.testmuai.com/blog/agentic-ai-testing-tools/
- Launch YC: Propolis: Building Synthetic Users | Y Combinator: https://www.ycombinator.com/launches/NYt-propolis-building-synthetic-users

### Vercel agent-browser dogfood skill exploratory testing web app

- skill-data/dogfood/SKILL.md: https://github.com/vercel-labs/agent-browser/blob/main/skill-data/dogfood/SKILL.md
- docs/content/docs/skills.mdx: https://github.com/vercel-labs/agent-browser/blob/main/docs/content/docs/skills.mdx
- add dogfood skill for agent-driven exploratory qa: https://github.com/vercel-labs/agent-browser/pull/538
- Exploring Agent Browser: AI agents on the web - LogRocket Blog: https://blog.logrocket.com/exploring-agent-browser-ai-agents-web/
- skills/agent-browser/SKILL.md: https://github.com/vercel-labs/agent-browser/blob/main/skills/agent-browser/SKILL.md
- dogfood: Explore web applications end-to-end and generate structured dogfood reports with evidence | skills.rest: https://skills.rest/skill/dogfood-vercel-labs
- Dogfood — Agent Skill for vercel-labs/agent-browser: https://agskills.dev/vercel-labs/agent-browser/dogfood

### GUI agent non-crash functional bug detection exploratory testing LLM benchmark paper

- GUITester: Enabling GUI Agents for Exploratory Defect Discovery - ACL Anthology: https://aclanthology.org/2026.findings-acl.946/
- Seeing is Believing: Vision-driven Non-crash Functional Bug Detection for Mobile Apps (ICSE 2026 - Journal-first Papers) - ICSE 2026: https://conf.researchr.org/details/icse-2026/icse-2026-journal-first-papers/26/Seeing-is-Believing-Vision-driven-Non-crash-Functional-Bug-Detection-for-Mobile-Apps
- A Detection Method for Text Input-Induced Non-Crashing Functional Bugs in Mobile GUI Testing: https://doi.org/10.1109/aetcse69203.2026.11504024
- GUITAR-Bench: Benchmarking GUI Agents for Oracle-Free Traversal Testing with Synthesized Defects: https://arxiv.org/abs/2611.35635
- Seeing is Believing: Vision-driven Non-crash Functional Bug Detection for Mobile Apps: https://arxiv.org/abs/2407.03037
- Seeing is Believing: Vision-driven Non-crash Functional Bug Detection for Mobile Apps: https://arxiv.org/html/2407.03037

### automated detection of layout alignment overlap inconsistent spacing font size DOM geometry design lint tool

- knothhe/react-layout-audit: https://github.com/knothhe/react-layout-audit
- Boxy — Spatial Layout Linter for Playwright: https://luptonm.github.io/boxy/
- README.md: https://github.com/creynir/snug/blob/main/README.md
- aselhid/uilint: https://github.com/aselhid/uilint
- gholtzap/lintapple: https://github.com/gholtzap/lintapple
- hiimbomb1999/mcp-perfectpixel: https://github.com/hiimbomb1999/mcp-perfectpixel
- LOsioChico/layout-lint-mcp: https://github.com/losiochico/layout-lint-mcp

### evaluator agent separate from generator frontend design harness Playwright grading criteria Anthropic engineering

- Harness design for long-running apps \ Anthropic: https://www.anthropic.com/research/harness-design-long-running-apps
- Anthropic's Three-Agent Harness is the Closest to Complete. Here's the Last Step. - DEV Community: https://dev.to/bala_paranj_059d338e44e7e/anthropics-three-agent-harness-is-the-closest-to-complete-heres-the-last-step-98l
- The generator–evaluator loop · Everything Agents: https://everythingagents.org/topics/agent-harnesses/09-generator-evaluator
- Generator-Evaluator Harness Design: Anthropic's GAN-Inspired Architecture for Long-Running Apps - Just Understanding Data: https://understandingdata.com/posts/generator-evaluator-harness-design/
- agents/evaluator.md: https://github.com/jinsong-zhou/cc-harness/blob/main/agents/evaluator.md
- Beyond Single Agents: Anthropic's Harness Design for Long-Running AI Development (with 3 worked examples): https://gist.github.com/0xK8oX/0292e8da944ceb9226a7c2500b47124e

### LLM heuristic evaluation usability Nielsen accuracy compared to human experts false positives study

- Can GPT-4o Evaluate Usability Like Human Experts? A Comparative Study on Issue Identification in Heuristic Evaluation | Human-Computer Inter: https://dl.acm.org/doi/10.1007/978-3-032-05005-2_20
- An Exploratory Study on Prompting Strategies for LLM-Assisted Heuristic Evaluation of Web User Interfaces: https://doi.org/10.5753/sast.2026.30621
- Catching UX Flaws in Code: Leveraging LLMs to Identify Usability Flaws at the Development Stage: https://www.computer.org/csdl/proceedings-article/vl-hcc/2025/023300a152/2cJBRinpMWc
- Generating Automatic Feedback on UI Mockups with Large Language Models: https://people.eecs.berkeley.edu/~bjoern/papers/duan-heuristic-chi2024.pdf
- Smarter UX Evaluations? Comparing AI and Human Experts in Usability Analysis - Phuoc Thai, Fernando Montalvo, Promise Stephens, Jordan Sasse: https://journals.sagepub.com/doi/10.1177/10711813251369790

### LLM simulated users vs real users usability testing validity study limitations

- Evaluating the Trustworthiness of AI Personas in Paired Usability Testing: A Mixed-Methods Study with Looma.ai | Proceedings of the 2025 9th: https://dl.acm.org/doi/full/10.1145/3788149.3788233
- The Use of Large Language Models in HCI: A Critical Analysis of Synthetic Users | Proceedings of the Augmented Humans International Conferen: https://dl.acm.org/doi/full/10.1145/3745900.3746108
- SimUser: Generating Usability Feedback by Simulating Various Users Interacting with Mobile Applications | Proceedings of the 2024 CHI Confer: https://dl.acm.org/doi/full/10.1145/3613904.3642481
- Synthetic user testing: meaningful user emulation or stochastic parroting?: https://www.politesi.polimi.it/handle/10589/219860
- Meaningful User Emulation or Stochastic Parroting?: https://www.politesi.polimi.it/retrieve/43e1c48c-7da6-4c7b-be8b-a92502929dde/2024_4_Viana_Mundstock_Freitas.pdf
- AI Personas for UX Research in Large Scale Retail: https://ceur-ws.org/Vol-4249/paper2.pdf

### Propolis AI browser agents swarm QA autonomous canaries product

- Propolis: Hands off QA via intelligent browser agents. | Y Combinator: https://www.ycombinator.com/companies/propolis
- Launch HN: Propolis (YC P25) – Browser agents that QA your web app autonomously | Hacker News: https://news.ycombinator.com/item?id=45762012
- Datadog acquires Propolis | Datadog: https://www.datadoghq.com/blog/datadog-acquires-propolis/
- Propolis: AI swarms that eliminate QA by testing like real users | Product Hunt: https://www.producthunt.com/products/propolis
- Launch YC: Propolis: Building Synthetic Users | Y Combinator: https://www.ycombinator.com/launches/NYt-propolis-building-synthetic-users (seen above)
- Propolis Technologies 2026 Company Profile: Valuation, Investors, Acquisition | PitchBook: https://pitchbook.com/profiles/company/863159-41

### agent-browser dogfood skill Vercel report severity evidence repro video

- skill-data/dogfood/templates/dogfood-report-template.md: https://github.com/vercel-labs/agent-browser/blob/HEAD/skill-data/dogfood/templates/dogfood-report-template.md
- skill-data/dogfood/SKILL.md: https://github.com/vercel-labs/agent-browser/blob/main/skill-data/dogfood/SKILL.md (seen above)
- add dogfood skill for agent-driven exploratory qa: https://github.com/vercel-labs/agent-browser/pull/538 (seen above)
- Dogfood skill: agent collects evidence before confirming reproducibility: https://github.com/vercel-labs/agent-browser/issues/565
- dogfood - Test Web Apps With Repro Evidence - Skillstore: https://skillstore.io/skills/vercel-labs-dogfood
- skills/agent-browser/SKILL.md: https://github.com/vercel-labs/agent-browser/blob/main/skills/agent-browser/SKILL.md (seen above)

### PostHog session replay AI vision scanner friction detection self-driving issues

- Replay Vision - PostHog: https://posthog.com/replay-vision
- Creating scanners - Docs - PostHog: https://posthog.com/docs/replay-vision/creating-scanners
- Our session replays are opening their own pull requests - PostHog: https://posthog.com/blog/session-replays-opening-pull-requests
- Scanner prompts - Docs - PostHog: https://posthog.com/docs/replay-vision/scanner-prompts
- Getting a robot to watch for you – Session Replay pocket guide: https://posthog.com/learn/session-replay/pocket-guide/replay-vision
- Replay Vision watches the session recordings you never will - PostHog: https://posthog.com/blog/replay-vision

### AI design review agent pixel measurement screenshot DOM computed styles catches misalignment typography scale

- nv-minh/UI-perfect: https://github.com/nv-minh/UI-perfect
- ui-level: https://www.npmjs.com/package/ui-level
- Fzhiyu1/design-ruler: https://github.com/Fzhiyu1/design-ruler
- maxrihter/claude-pixel-perfect-agent: http://github.com/maxrihter/claude-pixel-perfect-agent
- EndeavorYen/i-see-1px: https://github.com/EndeavorYen/i-see-1px
- pixelpact: measurement for coding agents building UI: https://pixelpact.dev/

### bug report verification reproduce agent before filing reduces false positives web testing LLM verifier

- How I Check Agent-Filed Bug Reports - Unattended: https://beazley.org/p/verifying-ai-written-code/
- docs/blog-post.md: https://github.com/anthropics/defending-code-reference-harness/blob/main/docs/blog-post.md
- zhangyy0423/veripipe: https://github.com/zhangyy0423/veripipe
- argus-testing v0.6.0: https://pypi.org/project/argus-testing/0.6.0/
- prd.md: https://github.com/CalvinDobbs/aftershock/blob/main/prd.md
- (untitled): https://raw.githubusercontent.com/vercel-labs/agent-browser/HEAD/skill-data/dogfood/SKILL.md

### AI exploratory testing startup lessons learned too many low value bugs taste ranking human feedback

- Autonomous Testing Agent Benchmark in works: https://www.autoexplore.ai/pages/blog/what_should_we_measure_in_exploratory_testing/
- Launch HN: Momentic (YC W24) – Agents that catch bugs by using your app | Hacker News: https://news.ycombinator.com/item?id=50339913
- 289 tests, 23 bugs, 8 real: what we learned checking every finding our AI testing agent made - DEV Community: https://dev.to/testoptim-ai/289-tests-23-bugs-8-real-what-we-learned-checking-every-finding-our-ai-testing-agent-made-1po2
- AI IS NOT ENOUGH: https://sii.pl/wp-content/uploads/2026/08/CC-Testing-Hackathon-vol.2_EN-2.pdf
- How we generate AI evals from production corrections | Norman Engineering: https://norman.finance/de/en/blog/production-writes-our-ai-test-cases
- When a Test Fails: Solving Automated Triage — Outpost: https://outpost.ranger.net/post/when-a-test-fails-solving-automated-triage/ (seen above)

### visual regression testing AI Applitools Chromatic Percy agent review 2026 noise reduction

- Percy vs Applitools vs Chromatic: 2026 Tool Comparison | Crosscheck - Visual Bug Reporting Tool: https://crosscheck.cloud/blogs/percy-vs-applitools-vs-chromatic-visual-regression-testing/
- AI visual testing in 2026: what the AI actually does: https://argos-ci.com/blog/ai-visual-testing
- How is AI in Visual Testing Evolving in 2026? | Percy: https://percy.io/blog/ai-in-visual-testing
- Percy vs Applitools vs Chromatic: Visual Regression Tools Compared | QASkills.sh: https://qaskills.sh/blog/percy-vs-applitools-vs-chromatic-2026
- Visual regression testing tools compared side by side · UI Verify: https://uiverify.ai/docs/visual-regression-testing-tools
- Visual regression testing & self-healing test maintenance — Software Engineering | The State of Play: https://www.thestateofplay.ai/practice/visual-regression-testing-and-self-healing-test-maintenance

114 results, 109 different addresses.
ASSEMBLY_PROOF: head=3a4f17b37e10a9b740028fc81ce7afe325c676da result=PASS command=cargo check --workspace log=/home/pippenz/.gemini/antigravity-cli/brain/68bb2e87-0a89-424b-bb2e-3d9e7588665c/scratch/assembly.log

ASSEMBLY_PROOF: head=19c06e957a1c894d146736bba7631e91da43467a result=PASS command=cargo check --workspace log=/home/pippenz/.gemini/antigravity-cli/brain/68bb2e87-0a89-424b-bb2e-3d9e7588665c/scratch/assembly.log
ASSEMBLY_PROOF: head=4f4232f077b3e6e578b38fd4fe18a0af88b358b3 result=PASS command=cargo check --workspace log=/home/pippenz/.gemini/antigravity-cli/brain/68bb2e87-0a89-424b-bb2e-3d9e7588665c/scratch/assembly.log
ASSEMBLY_PROOF: head=570a9393aa86a930136e690eda149cdc6ef1b051 result=PASS command=cargo check --workspace log=/home/pippenz/.gemini/antigravity-cli/brain/68bb2e87-0a89-424b-bb2e-3d9e7588665c/scratch/assembly.log
