# ThreeVerse: conversational 3D asset studio

**Product specification · Version 2 · 2026-12-10 · Working name: ThreeVerse**

**Outcome:** A person who has never modeled in 3D can describe an asset, discuss the choices that matter, inspect the result, and export a file for a website, game, or VFX project. An experienced artist can specify constraints or use the same tools directly. The first release proves this journey for a static asset. Rigging, character emotes, and mesh cleanup extend it later.

## 1. What opening the app feels like

The Windows app opens to a chat composer: **“What would you like to make?”** The right panel, called the **podium**, is collapsed. The user can open it before generating anything; its empty state explains that the finished asset will appear there. Model addresses, technical controls, and job logs are not part of the opening experience. If setup is incomplete, chat offers a **Connect a model** action instead of accepting a job it cannot run.

For example, a user says, “Make a worn treasure chest for my mobile game.” Chat already knows the destination and the intended wear. It might ask, “Will the player be able to open it?” and offer **Yes, the lid should move independently**, **No, it’s scenery**, or a typed answer. If the user is unsure, chat can explain the tradeoff. This is an example of reasoning from the request, not a scripted question for every chest.

## 2. Conversation and model responsibilities

There is **one configured vision-capable language model** and three roles. The image generator and 3D generator are separate tools. A text-only LLM does not satisfy setup. Main Chat is the only role that speaks to the user.

| Role | Receives | Delivers |
|---|---|---|
| Main Chat | Conversation, relevant asset or image selection, current job status | Natural replies, useful choices with recommendations, a compact asset brief, and authorized actions for the other roles or app tools |
| Artist | Image requirements from the brief; for revisions, the exact image version, marked region, and comment | A detailed image prompt and one reference image per user request. No autonomous image quality loop |
| Creator | Brief for this run, selected 3D backend capabilities, and the approved reference when applicable | Detailed generation or edit prompts, a visual review of each valid candidate, and one selected 3D result |

There is no fixed question list or question count. Ask until the consequential details are clear. Cover intended use, visual quality, polygon requirements, parts, style, and materials **when relevant**. A beginner can say “runs well on a phone”; a professional can supply a triangle target. Identify must-haves separately from preferences. Show the short brief before generation so a mistaken assumption can be corrected. Ordinary conversation about an idea does not itself authorize a generation.

Keep the full conversation available to the user, but pass only the relevant brief and inputs to specialists. A running job uses the brief it started with. A later chat message can discuss or request a change without silently changing which target the current candidate is reviewed against.

### Guide the user to a usable download

Main Chat offers each relevant optional task separately. Before running it, explain in one plain sentence what it changes and why the user might want it, then let them accept, skip, or do it themselves. Agreeing to rig a character does not approve adding a wave or cleaning up its mesh. An explicit request such as “rig it for me” already answers the rigging question: briefly explain the action and proceed. “Download the exact original” goes straight to the untouched generator file, with no detour through optional tasks. Internal steps such as polling and private visual review remain in the background.

Ask about what the asset should **do in its destination** whenever the answer changes what needs to be delivered. A visitor spinning an object on a website, a lid that opens, and a character waving are three different requirements. If the user already described the behavior, act on it; otherwise ask the smallest useful question in everyday language. Do not routinely ask every website creator about animation.

For example, “I want a little robot on my homepage that moves” leaves a useful question: **“What should visitors see: the whole robot turning, the robot waving, or something else?”** From the answer:

* **Visitors drag to turn it:** deliver a static model suitable for an interactive viewer. No skeleton is needed. Explain that dragging is a viewer control; downloading the model does not add that control to the website.
* **It waves on its own:** when supported, Main Chat arranges the compatible rig, applies a wave, previews it, and checks that the clip plays after export. The user need not know the words “rig,” “skin weights,” or “animation clip.” A web viewer still needs to play the included clip.
* **It will be animated later:** prepare the movable parts or rig requested for the destination, without baking in an unwanted movement.
* **“I’ll rig it myself in Blender”:** treat this as a manual handoff. Skip automatic rigging and animation, even if the user wants the finished character to move. Offer **Download unrigged model** as soon as the generated mesh is ready. If a rigged version already exists, export the preserved pre-rig version and keep both versions available.

Apply the same rule to future tools: capture the desired outcome in the brief, ask about tradeoffs that affect it, run the supported operations for the user, and verify the **downloaded version** has the promised properties. For example, if a user wants a lighter file, offer to reduce its size, preserve the original, and report the actual exported size. Cleanup remains optional. If the installed tools cannot deliver the requested outcome, say so before starting and offer a supported alternative; do not present a static preview as a finished animated asset.

## 3. Connect a deployment and route by capability

Under **Settings → Models**, the user connects the shared vision LLM, a 3D model, and an image model when the workflow requires one. The user deploys the services. Support a compatible endpoint on their PC, Modal, Kaggle, or Google Colab. A notebook page link is not itself a model endpoint. Save profiles, test connectivity, and let a user replace an expired notebook URL without re-entering the brief. Show which service receives the chosen inputs. No implicit hosted fallback.

Check the selected model's actual input and output types, including whether it supports edits and which file type it returns. Do not infer capabilities from a brand name. If capabilities cannot be established, explain what is missing.

* **Text to 3D supported:** Creator may send the detailed text prompt directly.
* **Image required:** Artist creates a reference in chat, or the user provides one. Main Chat sends Creator the **specific user-approved image version**. If the deployed service silently turns text into an image internally, that does not satisfy the user-visible reference approval flow for an image-only model.
* **Required service unavailable:** Preserve the brief and offer the relevant connection action. Never show a placeholder asset as a successful generation.

## 4. Image cards and visual feedback

1. When Artist starts, an image card appears in the conversation. Its silhouette animates, with a loading indicator and a percentage if the backend reports real progress. Otherwise show a stage such as “Creating reference image.” Animation must not invent progress or consume LLM tokens.
2. On delivery, move **the same card** to the latest completed point in the conversation and reveal the image inside it. There is no second card or empty shell left at its old position.
3. Clicking the image opens a larger modal. **Comment** lets the user mark the relevant area, type an instruction, and send it to Main Chat. For example: “Change this buckle to brass; leave the strap brown.”
4. Main Chat hands that version, region, and comment to Artist immediately. Use a localized edit if supported. Otherwise explain that other details may change and generate a new version. The previous version remains available. An edit request is not automatic approval of the new image.

## 5. 3D generation and private visual review

Starting Creator displays a small animated **“3D generation running in background”** card. The user can continue chatting. Intermediate geometry, internal prompts, and review screenshots do not enter the transcript or podium.

For each valid candidate, capture **front, back, left, right, top, and bottom** views. Creator compares them with the brief, its visible must-haves, and any approved reference. The score estimates visual agreement; it does not verify topology, polygon count, rig behavior, or suitability for an engine.

| Review finding | Behavior within the run |
|---|---|
| Exact visual match: no visible discrepancy from the stated requirements | Stop immediately, including on attempt one. |
| Above 90%, with a visible discrepancy | Close match. Keep the candidate; use the remaining allowance to address the discrepancy if appropriate. |
| 80% through 90%, inclusive | Good but imperfect. Track what differs for the next attempt. |
| Below 80% | Far from intent. Reconsider the prompt and regenerate if an attempt remains. |

**Three attempts total per run**, including the first generation. Where supported, request a targeted fix and describe what to preserve. With generation-only models, vary the prompt wording to fix the mismatch while retaining the intended style; do not silently turn one request into three different art directions. Rank by visible must-haves as well as overall similarity.

If no exact match is obtained, deliver the **closest valid candidate**, even if an earlier attempt was better than the last. State the material mismatch plainly; do not label a poor result a success. Only the user starts another run. If there is no valid candidate, deliver an error instead. Delete temporary review screenshots after final delivery; cancellation, failures, and recovery after interruption must also clean them up. Keep the selected asset independently of the temporary review images.

## 6. Job delivery without interrupting chat

The boundary is **Send**, not the first streamed word. The app, rather than the LLM, owns delivery order for image and 3D results and errors.

| Main Chat state when a job finishes | What the user sees |
|---|---|
| Idle, including when the user is typing an unsent draft | Deliver immediately. Do not clear the draft, move its caret, or take keyboard focus. |
| Message sent; the reply is being prepared | Queue the event. Nothing appears between the user's message and the start of the reply. |
| Reply streaming | Update existing progress indicators in place. Hold completion, errors, image-card relocation, and automatic podium opening until the reply ends. |
| Reply finishes, fails, or the user stops the reply | Deliver queued events once, in arrival order, to the conversation and job they belong to. Stopping a chat reply does not cancel generation. |

Main Chat gets priority over the next background LLM request. Long GPU jobs and network calls must not block the composer or viewport. This is a responsiveness requirement, not a promise that one busy GPU can perform several inference calls simultaneously.

## 7. Podium, editing, and export

Spectral already defines three user-facing features here: **rigging, optional mesh cleanup, and applying humanoid animation clips (emotes)**. Main Chat and the panel controls expose the same features. Blender tools may implement individual steps, such as reducing a mesh's triangle count. The feature list does not require Blender to perform every step; the 50 emotes are a planned library of animation clips, not 50 Blender tools.

At delivery the podium opens automatically with the selected asset. Support click-and-hold drag for 360° orbit, zoom, and preset views. Users can collapse or reopen the panel; ordinary progress updates do not reopen it. New user-requested edits create versions so an unwanted regeneration never overwrites an accepted asset.

| Operation | Product behavior |
|---|---|
| Export | Export the selected version. Start with static GLB. Export never starts cleanup. A user may keep different versions for a website, a game, or VFX. Validate the exported file rather than relying on a screenshot of the source. |
| Mesh cleanup | Optional, through chat or direct controls. Ask only for constraints not already known; explain quality and size tradeoffs. Apply the requested operation to a new version. Keep the original available if fine details, textures, or deformation suffer. |
| Rig | Chat and the **Rig** button invoke the same operation. For a suitable prop, a lid can be rigged to move independently around its hinge. Creating its open/close animation may be left to the user's game engine. |
| Character emotes | The product target is **50 selectable movements** for compatible rigged characters, including walk, run, wave, and dance. Users can request one in chat or select a card. Preview the actual animation and verify the intended rig/clip survives export before claiming support. Do not offer humanoid motions for a chest. |

Advanced settings hold connection profiles, model choices and supported quality, polygon, and budget controls. Manual controls and chat invoke the same validated operations. Other Meshy- or Tripo-like editing tools are not implied acceptance criteria; specify each additional tool separately.

### Mesh cleanup: what ships and when

“Make it lighter” and “fix something broken” are different requests. For a slow-loading web asset, first inspect triangle count, exported file size, and how much of the file is texture data. If textures dominate, explain why simplifying the mesh may do little for download size. If the goal is smoother rendering, a lower triangle count may still help. Do not promise a speedup from triangle count alone.

| Stage | Operation in chat and on the podium | What the user can verify |
|---|---|---|
| First cleanup release | **Reduce triangle count.** Simplify the selected mesh on a copy. Explain that fine detail or the outline can change. Accept a target count from a professional or suggest a target based on the intended use. | Show original and resulting triangle counts, actual file sizes, and a visual comparison. The user chooses which version to download. |
| Next | **Remove unused geometry.** Remove unreferenced vertices and zero-area triangles on supported meshes. Do not treat small visible details, separate parts, or coincident vertices at texture seams as waste. | Report what was removed. Check the outline, visible surfaces, materials, and UV seams against the source before offering the result. |
| Later, one repair at a time | **Repair a surface issue.** Identify and preview a specific defect, such as a reversed patch or a small unintended hole. Explain the proposed change before applying it. | The user can confirm or skip the marked repair. For example, closing a pinhole must not also seal the intended mouth of a vase. |

These are independent actions, not a three-step routine. Export runs none of them. **Download original** returns the generator's file byte for byte; **Download unrigged** describes the absence of a rig and can refer to a cleaned version if the user selects it. Remeshing, retopology, and texture optimization are outside the initial cleanup scope.

### What Blender contributes

Users do not need to open Blender for supported in-app operations. Build on the existing Blender-based triangle reduction work and validate it before release. Blender's Decimate modifier is one way to simplify geometry; a library such as meshoptimizer is another. Neither method, by itself, repairs holes or supplies a rig.

Rigging can use a skeleton and vertex weights for a deforming character, or a separate part and a hinge pivot for a rigid lid. An emote is a motion clip: apply it directly to a compatible skeleton or map it to a different skeleton (retargeting) before claiming compatibility. Blender can help with these operations, but the product does not require every operation to use Blender or a fourth agent. Main Chat calls the supported tool the user requested.

## 8. Limits, disconnections, and ownership

* Keep token use under explicit limits. Use a compact brief, bounded visual inputs, and short review findings. Progress, animations, polling, and connection retries make no LLM calls just to update status. Track LLM usage separately from GPU attempts and user-requested image revisions. Stop and explain before exceeding a configured budget.
* On a connection disruption, attempt to reconnect to the affected LLM, image service, or 3D service **up to five times**. Recover the existing job by identity; do not count reconnection as a fresh generation attempt. If submission status is unknown, do not resubmit automatically. If all attempts fail, explain the next action and preserve inputs.
* Main Chat explains image and 3D failures in plain language. If the LLM is offline, the app itself displays the status. Distinguish **Stop reply** from **Cancel job**. A cancelled job cannot later appear as a new success because of a delayed provider event.
* Preserve local workspaces, accepted versions, and connection secrets through the rework. Only the selected services receive the inputs necessary for the requested operation. A local-only configuration should work offline after setup.

## 9. Release sequence and acceptance

**First release: one usable static asset.** Deliver setup, conversation, capability routing, Artist approval and revision when needed, Creator's bounded review, asynchronous delivery, podium, and original GLB export. First prove one real deployment end to end. Track local PC, Modal, Colab, and Kaggle separately; a launcher or a mock response is not evidence that a platform generated a usable asset.

| Acceptance scenario | Observable pass condition |
|---|---|
| Beginner requests a chest for a game | They reach an exported GLB that reopens with the expected appearance, without writing a model prompt or using an external repair tool. |
| Backend only accepts an image | Reject the first reference, annotate a region, approve the revision. Creator receives the approved version only. |
| An earlier candidate is better | With three nonexact candidates, only the closest is delivered. With an exact first candidate, no second submission occurs. No review screenshots remain after delivery. |
| Completion races with chat | Test image success and a 3D error while typing, while awaiting first token, and mid-stream. Draft and focus survive; events appear once at the specified boundary; the image card is moved, not copied. |
| Connection drops after submission | Reconnect to the same job without a duplicate submission. After five unsuccessful reconnections, show an actionable message. |
| User opens an existing workspace | Prior assets and selected versions remain readable and exportable. Generating a revision does not overwrite them. |

**Subsequent releases:** add optional cleanup with before/after inspection; then rigging and character emotes with functional validation. Release each operation only for the inputs and destinations actually tested. Exact model selections, numerical token defaults, and the 50-clip inventory are implementation decisions still to validate.

**Acceptance for guided motion:** Given a supported character and “make it wave on my website,” the user can download a model with a working wave through chat alone. Reopen the exported file in a compatible web viewer, play the included clip, and observe the wave. For “I only want visitors to rotate it,” the same flow delivers a static model without running rigging. In the static-only release, explain the motion limitation before offering a static alternative.

**Acceptance for manual handoff:** Given “I'll rig it myself,” the user can download the unrigged GLB without waiting for rigging or cleanup. Import it into Blender and confirm the intended mesh and materials are present with no generated armature or animation clips.

**Acceptance for the first cleanup release:** On a dense static prop, request triangle reduction in chat and compare the original with the simplified copy in the podium. Reopen the exported copy and verify its reported triangle count and retained materials. Export the original afterward and compare its file hash to the generator output: they must match. Repeat with a low-triangle asset dominated by a large texture; asking why it downloads slowly must not start triangle reduction. If cleanup fails or is cancelled, the prior version must remain usable.

## 10. Build decision: new workspace experience, existing desktop foundation

**Recommendation: rework the application in place, with a new chat workspace.** The product change is substantial at the point of interaction: a studio organized around tool panels cannot become this conversation simply by adding a chat sidebar. But replacing file handling, job recovery, and model transport would spend effort on problems already addressed.

| Keep and verify | Build or replace |
|---|---|
| Local SQLite workspaces and asset versions; durable jobs and cancellation; endpoint profiles; GLB inspection, viewport, and export | Chat as the opening screen; brief and role handoffs; shared vision-model scheduling; delivery queue; annotated image cards; six-view review; podium interaction |
| Existing desktop runtime and deployment service as integration starting points | Capability checks and live acceptance for each selected backend; real rig, emote, and cleanup acceptance where existing evidence is insufficient |

Start by driving a single real generation through the new chat surface and existing job and asset interfaces. Verify that an old workspace still opens and exports. If a specific subsystem blocks that milestone, replace that subsystem against the same acceptance test. A second application or database is not required by the product direction.

Baseline evidence: [existing product delivery](../main/docs/PRD.md), [desktop application modules](../main/apps/desktop/src/threeverse_desktop/), and [deployment service and platform notes](../main/services/gen3d/README.md). These describe the starting point, not proof that this proposed experience has shipped.

## 11. Naming decision

**Use ThreeVerse internally. Choose a different public name before launch.** Of the two candidates, *Spectral* is the editorial preference: short, easy to say, and fitting for a visual tool. Neither name has a clean public search result in this field.

| Candidate | Public use found on 2026-12-10 | Implication |
|---|---|---|
| Spectral | [Spectral's official documentation](https://spectralunreal.com/docs/getting-started/supported-platforms-and-systems) identifies an Unreal Engine lighting plugin using the exact name. [Spectral Labs](https://huggingface.co/spectral-labs) also publishes image-to-3D CAD work. | Exact collision in game tooling; adjacent use in AI and 3D. |
| ThreeVerse | [Threeverse](https://github.com/VeinSyct/Threeverse) is the published name of a 3D engine. Separately, [Triverse AI's studio](https://triverse.ai/tutorials/overview-triverse-studio) offers reference images and text/image-to-3D generation. | An exact spelling collision apart from capitalization, plus a similar-sounding name in this app's precise category. The public engine listing establishes use, not ongoing maintenance. |

This is a public product-name search. It does not establish trademark, domain, app-store, or social-handle availability. No application rename is part of this specification.
