import { describe, expect, it } from "vitest";
import {
  chatReducer,
  hasWorkInFlight,
  imageCardState,
  initialChatState,
  lastJobFellThrough,
  liveReplyNeedsRestoring,
  orderForDisplay,
  pictureInProgress,
  settledJobEvents,
  type Brief,
  type ChatState,
  type DeliveryEvent,
} from "./reducer";

function cardStarted(cardId: string): DeliveryEvent {
  return {
    conversationId: "ws",
    cardId,
    kind: { kind: "cardStarted", stage: "Creating reference image" },
  };
}

function cardMoved(cardId: string, versionId: string): DeliveryEvent {
  return {
    conversationId: "ws",
    cardId,
    kind: { kind: "cardMoved", versionId },
  };
}

function jobProgress(jobId: string, percent: number): DeliveryEvent {
  return {
    conversationId: "ws",
    jobId,
    kind: { kind: "progress", stage: "Creating your model", percent },
  };
}

describe("chat reducer delivery invariants", () => {
  it("preserves an unsent draft across image success and a 3D error", () => {
    let state: ChatState = chatReducer(initialChatState, {
      type: "draft_changed",
      text: "make the lid brass — still typing",
    });
    state = chatReducer(state, { type: "delivery", event: cardStarted("card-1") });
    state = chatReducer(state, {
      type: "delivery",
      event: cardMoved("card-1", "v1"),
      imageDataUrl: "data:image/png;base64,AAAA",
    });
    state = chatReducer(state, {
      type: "delivery",
      event: {
        conversationId: "ws",
        jobId: "job-1",
        kind: { kind: "error", message: "that service could not finish" },
      },
    });
    expect(state.draft).toBe("make the lid brass — still typing");
    expect(
      state.items.filter((i) => i.type === "imageCard"),
    ).toHaveLength(1);
  });

  it("moves the image card instead of copying it", () => {
    let state: ChatState = chatReducer(initialChatState, {
      type: "delivery",
      event: cardStarted("card-1"),
    });
    state = chatReducer(state, {
      type: "user_sent",
      id: "u1",
      text: "make a chest",
    });
    state = chatReducer(state, { type: "token", text: "Here is a picture." });
    state = chatReducer(state, { type: "reply_ended" });
    state = chatReducer(state, {
      type: "delivery",
      event: cardMoved("card-1", "v1"),
      imageDataUrl: "data:image/png;base64,AAAA",
    });
    const cards = state.items.filter((i) => i.type === "imageCard");
    expect(cards).toHaveLength(1);
    // The single card is now after the assistant reply: moved to the
    // latest completed point, no empty shell left behind.
    expect(state.items[state.items.length - 1]?.type).toBe("imageCard");
    expect(state.items.map((i) => i.type)).toEqual(["user", "assistant", "imageCard"]);
  });

  it("updates a job card in place without moving it", () => {
    let state: ChatState = chatReducer(initialChatState, {
      type: "delivery",
      event: {
        conversationId: "ws",
        jobId: "job-9",
        kind: { kind: "jobStarted", stage: "3D generation running in background" },
      },
    });
    state = chatReducer(state, {
      type: "user_sent",
      id: "u1",
      text: "and a lid please",
    });
    const jobIndexBefore = state.items.findIndex((i) => i.type === "job");
    state = chatReducer(state, { type: "delivery", event: jobProgress("job-9", 42) });
    const jobIndexAfter = state.items.findIndex((i) => i.type === "job");
    expect(jobIndexAfter).toBe(jobIndexBefore);
    const job = state.items[jobIndexAfter];
    expect(job?.type === "job" && job.percent).toBe(42);
    expect(state.draft).toBe("");
  });

  it("updates the job card stage in place and shows the final message on it", () => {
    let state: ChatState = chatReducer(initialChatState, {
      type: "draft_changed",
      text: "still typing my answer",
    });
    state = chatReducer(state, {
      type: "delivery",
      event: {
        conversationId: "ws",
        jobId: "job-7",
        kind: { kind: "jobStarted", stage: "3D generation running in background" },
      },
    });
    const before = state.items.findIndex((i) => i.type === "job");
    expect(before).toBeGreaterThanOrEqual(0);

    // Review stages update the same card in place.
    state = chatReducer(state, {
      type: "delivery",
      event: {
        conversationId: "ws",
        jobId: "job-7",
        kind: { kind: "progress", stage: "Checking the result" },
      },
    });
    expect(state.items.findIndex((i) => i.type === "job")).toBe(before);
    let job = state.items[before];
    expect(job?.type === "job" && job.stage).toBe("Checking the result");
    expect(job?.type === "job" && job.message).toBeNull();

    // Completion carries the plain matched/mismatched wording.
    state = chatReducer(state, {
      type: "delivery",
      event: {
        conversationId: "ws",
        jobId: "job-7",
        kind: {
          kind: "completed",
          versionId: "v7",
          opensPodium: true,
          message:
            "Here is your chest. This is the closest version I made. It matched: curved lid. Still different: the bands are missing.",
        },
      },
    });
    job = state.items[before];
    expect(job?.type === "job" && job.done).toBe(true);
    expect(job?.type === "job" && job.message).toContain("bands are missing");
    expect(state.draft).toBe("still typing my answer");
    expect(state.podiumOpen).toBe(true);
  });

  it("leaves a finished job finished no matter which order the snapshot lands in", () => {
    const started: DeliveryEvent = {
      conversationId: "ws",
      jobId: "job-race",
      kind: { kind: "jobStarted", stage: "3D generation running in background" },
    };
    const done: DeliveryEvent = {
      conversationId: "ws",
      jobId: "job-race",
      kind: { kind: "completed", versionId: "v1", opensPodium: false },
    };
    // Terminal first, stale running snapshot second: no running
    // card may be resurrected (the finished id is remembered).
    let late = chatReducer(initialChatState, { type: "delivery", event: done });
    late = chatReducer(late, { type: "delivery", event: started });
    expect(late.finishedJobIds).toContain("job-race");
    expect(
      late.items.some((i) => i.type === "job" && !i.done),
    ).toBe(false);
    // Running snapshot first, terminal second.
    let early = chatReducer(initialChatState, { type: "delivery", event: started });
    early = chatReducer(early, { type: "delivery", event: done });
    let job = early.items.find((i) => i.type === "job");
    expect(job?.type === "job" && job.done).toBe(true);
    // A late error after completion cannot reopen the card either.
    const failed: DeliveryEvent = {
      conversationId: "ws",
      jobId: "job-race",
      kind: { kind: "error", message: "late failure" },
    };
    const afterError = chatReducer(early, { type: "delivery", event: failed });
    job = afterError.items.find((i) => i.type === "job");
    expect(job?.type === "job" && job.done).toBe(true);
    expect(job?.type === "job" && job.error).not.toBe("late failure");
  });

  it("opens the podium only when a completed event is delivered", () => {
    let state: ChatState = chatReducer(initialChatState, {
      type: "delivery",
      event: {
        conversationId: "ws",
        jobId: "job-9",
        kind: { kind: "jobStarted", stage: "3D generation running in background" },
      },
    });
    expect(state.podiumOpen).toBe(false);
    state = chatReducer(state, {
      type: "delivery",
      event: {
        conversationId: "ws",
        jobId: "job-9",
        kind: { kind: "completed", versionId: "v9", opensPodium: true },
      },
    });
    expect(state.podiumOpen).toBe(true);
  });

  it("puts nothing between the user message and the reply start", () => {
    let state: ChatState = chatReducer(initialChatState, {
      type: "user_sent",
      id: "u1",
      text: "make a chest",
    });
    state = chatReducer(state, { type: "token", text: "Sure — " });
    state = chatReducer(state, { type: "token", text: "a curved lid?" });
    expect(state.items.map((i) => i.type)).toEqual(["user", "assistant"]);
    const assistant = state.items[1];
    expect(assistant?.type === "assistant" && assistant.text).toBe("Sure — a curved lid?");
    expect(state.replyStreaming).toBe(true);
    state = chatReducer(state, { type: "reply_ended" });
    expect(state.replyStreaming).toBe(false);
  });

  it("keeps a single brief card and does not treat an edit as approval", () => {
    const brief = {
      title: "Chest",
      intendedUse: "game",
      mustHaves: ["lid"],
      preferences: [],
      style: "",
      materials: ["wood"],
      polygonTarget: null,
    };
    let state: ChatState = chatReducer(initialChatState, {
      type: "delivery",
      event: cardStarted("card-1"),
    });
    state = chatReducer(state, {
      type: "delivery",
      event: cardMoved("card-1", "v1"),
      imageDataUrl: "data:image/png;base64,AAAA",
    });
    state = chatReducer(state, { type: "brief_proposed", brief });
    state = chatReducer(state, {
      type: "brief_proposed",
      brief: { ...brief, title: "Chest, brass corners" },
    });
    expect(state.items.filter((i) => i.type === "brief")).toHaveLength(1);
    // A revised image arrives unapproved; the earlier version stays.
    state = chatReducer(state, {
      type: "delivery",
      event: cardMoved("card-1", "v2"),
      imageDataUrl: "data:image/png;base64,BBBB",
    });
    const cardItem = state.items.find((i) => i.type === "imageCard");
    expect(cardItem?.type === "imageCard" && cardItem.card.versionId).toBe("v2");
    expect(cardItem?.type === "imageCard" && cardItem.card.versions).toEqual(["v1", "v2"]);
    expect(cardItem?.type === "imageCard" && cardItem.card.approvedVersionId).toBeNull();
    expect(state.approvedImageVersionId).toBeNull();
    state = chatReducer(state, { type: "image_approved", versionId: "v2" });
    expect(state.approvedImageVersionId).toBe("v2");
    // Approving an earlier version from history records it on the
    // owning card even though v2 is current.
    state = chatReducer(state, { type: "image_approved", versionId: "v1" });
    expect(state.approvedImageVersionId).toBe("v1");
    const earlierCard = state.items.find((i) => i.type === "imageCard");
    expect(
      earlierCard?.type === "imageCard" && earlierCard.card.approvedVersionId,
    ).toBe("v1");
    expect(earlierCard?.type === "imageCard" && earlierCard.card.versionId).toBe("v2");
  });

  it("keeps appending tokens to the tracked reply when items land after it", () => {
    let state: ChatState = chatReducer(initialChatState, {
      type: "user_sent",
      id: "u1",
      text: "make a chest",
    });
    state = chatReducer(state, { type: "token", text: "Here is " });
    // A notice and a job card arrive while the reply streams.
    state = chatReducer(state, {
      type: "notice_added",
      id: "n1",
      text: "meanwhile",
    });
    state = chatReducer(state, {
      type: "delivery",
      event: {
        conversationId: "ws",
        jobId: "job-1",
        kind: { kind: "jobStarted", stage: "3D generation running in background" },
      },
    });
    state = chatReducer(state, { type: "token", text: "your chest." });
    const assistants = state.items.filter((i) => i.type === "assistant");
    expect(assistants).toHaveLength(1);
    expect(assistants[0]?.type === "assistant" && assistants[0].text).toBe(
      "Here is your chest.",
    );
    expect(state.items.map((i) => i.type)).toEqual([
      "user",
      "assistant",
      "notice",
      "job",
    ]);
    state = chatReducer(state, { type: "reply_ended" });
    expect(state.activeReplyId).toBeNull();
  });

  it("restores saved version history and approved version on cards_loaded", () => {
    const state = chatReducer(initialChatState, {
      type: "cards_loaded",
      cards: [
        {
          cardId: "card-1",
          versionId: "v2",
          state: "ready",
          stage: "Reference image ready",
          percent: null,
          versions: ["v1", "v2"],
          approvedVersionId: "v1",
        },
      ],
    });
    const cardItem = state.items.find((i) => i.type === "imageCard");
    if (!cardItem || cardItem.type !== "imageCard") throw new Error("card");
    expect(cardItem.card.versions).toEqual(["v1", "v2"]);
    expect(cardItem.card.approvedVersionId).toBe("v1");
    expect(cardItem.card.versionId).toBe("v2");
    expect(state.approvedImageVersionId).toBe("v1");
  });

  it("thumbnail loads never change the restored approved reference", () => {
    let state = chatReducer(initialChatState, {
      type: "cards_loaded",
      cards: [
        {
          cardId: "card-1",
          versionId: "v1",
          state: "ready",
          stage: "Reference image ready",
          percent: null,
          versions: ["v1"],
          approvedVersionId: "v1",
        },
        {
          cardId: "card-2",
          versionId: "v2",
          state: "ready",
          stage: "Reference image ready",
          percent: null,
          versions: ["v2"],
          approvedVersionId: "v2",
        },
      ],
    });
    // The last restored approval is the generation reference.
    expect(state.approvedImageVersionId).toBe("v2");
    // A late thumbnail for the earlier card (even one flagged
    // approved) updates only its pixels.
    state = chatReducer(state, {
      type: "image_data_loaded",
      cardId: "card-1",
      versionId: "v1",
      imageDataUrl: "data:image/png;base64,V1",
      approved: true,
    });
    expect(state.approvedImageVersionId).toBe("v2");
    const card1 = state.items.find(
      (i) => i.type === "imageCard" && i.card.cardId === "card-1",
    );
    expect(card1?.type === "imageCard" && card1.card.imageDataUrl).toContain("V1");
    expect(card1?.type === "imageCard" && card1.card.approvedVersionId).toBe("v1");
  });

  it("clears prior pixels when cardMoved changes the version without new pixels", () => {
    let state: ChatState = chatReducer(initialChatState, {
      type: "delivery",
      event: cardStarted("card-1"),
    });
    state = chatReducer(state, {
      type: "delivery",
      event: cardMoved("card-1", "v1"),
      imageDataUrl: "data:image/png;base64,V1",
    });
    // Same version again: pixels stay.
    state = chatReducer(state, { type: "delivery", event: cardMoved("card-1", "v1") });
    let cardItem = state.items.find((i) => i.type === "imageCard");
    expect(cardItem?.type === "imageCard" && cardItem.card.imageDataUrl).toContain("V1");
    // New version, no pixels delivered with the move: stale pixels go.
    state = chatReducer(state, { type: "delivery", event: cardMoved("card-1", "v2") });
    cardItem = state.items.find((i) => i.type === "imageCard");
    expect(cardItem?.type === "imageCard" && cardItem.card.versionId).toBe("v2");
    expect(cardItem?.type === "imageCard" && cardItem.card.imageDataUrl).toBeNull();
  });

  it("ignores an image fetch that resolves for a superseded version", () => {
    let state: ChatState = chatReducer(initialChatState, {
      type: "delivery",
      event: cardStarted("card-1"),
    });
    state = chatReducer(state, {
      type: "delivery",
      event: cardMoved("card-1", "v1"),
      imageDataUrl: "data:image/png;base64,V1",
    });
    state = chatReducer(state, { type: "delivery", event: cardMoved("card-1", "v2") });
    // The v1 fetch lands late, claiming approval: both ignored.
    const stale = chatReducer(state, {
      type: "image_data_loaded",
      cardId: "card-1",
      versionId: "v1",
      imageDataUrl: "data:image/png;base64,V1-LATE",
      approved: true,
    });
    expect(stale).toBe(state);
    // The current version's fetch still lands.
    state = chatReducer(state, {
      type: "image_data_loaded",
      cardId: "card-1",
      versionId: "v2",
      imageDataUrl: "data:image/png;base64,V2",
      approved: false,
    });
    const cardItem = state.items.find((i) => i.type === "imageCard");
    expect(cardItem?.type === "imageCard" && cardItem.card.imageDataUrl).toContain("V2");
    expect(state.approvedImageVersionId).toBeNull();
  });
});

const sampleBrief: Brief = {
  title: "Chest",
  intendedUse: "game prop",
  mustHaves: [],
  preferences: [],
  style: "worn",
  materials: [],
  polygonTarget: null,
};

describe("test-night fixes", () => {
  it("keeps the brief card last so Make it never scrolls away", () => {
    let state = chatReducer(initialChatState, { type: "user_sent", id: "u1", text: "a chest" });
    state = chatReducer(state, { type: "brief_proposed", brief: sampleBrief });
    state = chatReducer(state, { type: "user_sent", id: "u2", text: "more" });
    state = chatReducer(state, { type: "token", text: "Sure." });
    state = chatReducer(state, { type: "delivery", event: cardStarted("card-1") });
    const shown = orderForDisplay(state.items);
    expect(shown[shown.length - 1]?.type).toBe("brief");
    expect(shown.length).toBe(state.items.length);
  });

  it("syncs store versions into a card in place and keeps its pixels", () => {
    let state = chatReducer(initialChatState, {
      type: "delivery",
      event: cardMoved("card-1", "v1"),
    });
    state = chatReducer(state, {
      type: "image_data_loaded",
      cardId: "card-1",
      versionId: "v1",
      imageDataUrl: "data:v1",
    });
    state = chatReducer(state, {
      type: "cards_synced",
      cards: [
        {
          cardId: "card-1",
          versionId: "v1",
          state: "ready",
          stage: "Reference image ready",
          percent: null,
          versions: ["v1", "v0"],
          approvedVersionId: null,
          error: null,
        },
        {
          cardId: "card-2",
          versionId: "w1",
          state: "ready",
          stage: "Reference image ready",
          percent: null,
          versions: ["w1"],
          approvedVersionId: null,
          error: null,
        },
      ],
    });
    const cards = state.items.flatMap((i) => (i.type === "imageCard" ? [i.card] : []));
    expect(cards.map((c) => c.cardId)).toEqual(["card-1", "card-2"]);
    expect(cards[0]?.imageDataUrl).toBe("data:v1");
    expect(cards[0]?.versions).toEqual(["v1", "v0"]);
    expect(cards[1]?.imageDataUrl).toBeNull();
  });

  it("never lets an older store snapshot undo a newer live card event", () => {
    let state = chatReducer(initialChatState, {
      type: "delivery",
      event: cardMoved("card-1", "v1"),
    });
    // A re-read starts now…
    const readSeq = state.eventSeq;
    // …then the user asks for a revision: the card goes back to creating.
    state = chatReducer(state, {
      type: "delivery",
      event: {
        conversationId: "ws",
        cardId: "card-1",
        kind: { kind: "cardStarted", stage: "Creating revised reference picture" },
      },
    });
    // The re-read lands with the pre-revision "ready" snapshot.
    const stale = {
      cardId: "card-1",
      versionId: "v1",
      state: "ready" as const,
      stage: "Reference image ready",
      percent: null,
      versions: ["v1"],
      approvedVersionId: null,
      error: null,
    };
    state = chatReducer(state, { type: "cards_synced", readSeq, cards: [stale] });
    const card = state.items.flatMap((i) => (i.type === "imageCard" ? [i.card] : []))[0];
    expect(card?.state).toBe("creating");
    // A read that began after the event is applied as usual.
    state = chatReducer(state, {
      type: "cards_synced",
      readSeq: state.eventSeq,
      cards: [{ ...stale, versionId: "v2", versions: ["v1", "v2"] }],
    });
    const after = state.items.flatMap((i) => (i.type === "imageCard" ? [i.card] : []))[0];
    expect(after?.state).toBe("ready");
    expect(after?.versionId).toBe("v2");
  });

  it("keeps a failed card's reason across a reload", () => {
    const state = chatReducer(initialChatState, {
      type: "cards_loaded",
      cards: [
        {
          cardId: "card-1",
          versionId: null,
          state: "failed",
          stage: "That picture could not be made",
          percent: null,
          error: "That service couldn't use the request (it replied 400 Bad Request).",
        },
      ],
    });
    const card = state.items[0];
    expect(card?.type === "imageCard" && card.card.error).toContain("400");
  });

  it("settles a running job card from the store when its event never arrived", () => {
    let state = chatReducer(initialChatState, {
      type: "delivery",
      event: { conversationId: "ws", jobId: "job-1", kind: { kind: "jobStarted", stage: "x" } },
    });
    expect(hasWorkInFlight(state)).toBe(true);
    const events = settledJobEvents(state, "ws", [
      { id: "job-1", status: "succeeded", resultVersionId: "m3" },
      { id: "job-other", status: "failed", resultVersionId: null },
    ]);
    expect(events).toHaveLength(1);
    for (const event of events) state = chatReducer(state, { type: "delivery", event });
    const job = state.items[0];
    expect(job?.type === "job" && job.done && job.versionId).toBe("m3");
    expect(hasWorkInFlight(state)).toBe(false);
    expect(settledJobEvents(state, "ws", [
      { id: "job-1", status: "succeeded", resultVersionId: "m3" },
    ])).toHaveLength(0);
  });
});

describe("question card", () => {
  it("shows Molly's questions and clears them when the user replies", () => {
    let state: ChatState = chatReducer(initialChatState, {
      type: "user_sent",
      id: "u1",
      text: "lets create an image",
    });
    state = chatReducer(state, { type: "token", text: "A couple of quick questions." });
    state = chatReducer(state, { type: "reply_ended" });
    state = chatReducer(state, {
      type: "choices_proposed",
      questions: [
        {
          question: "What are you picturing?",
          options: ["A character", "An object"],
          recommended: 0,
        },
        {
          question: "What style?",
          options: ["Cute cartoon", "Realistic"],
          recommended: 1,
        },
      ],
    });
    const cards = state.items.filter((item) => item.type === "choices");
    expect(cards).toHaveLength(1);
    const card = cards[0];
    expect(card?.type === "choices" && card.questions).toHaveLength(2);
    expect(card?.type === "choices" && card.questions[0].question).toBe("What are you picturing?");
    expect(card?.type === "choices" && card.questions[1].recommended).toBe(1);

    // A newer set replaces the old card instead of stacking cards.
    state = chatReducer(state, {
      type: "choices_proposed",
      questions: [{ question: "Only?", options: ["A", "B"], recommended: null }],
    });
    expect(state.items.filter((item) => item.type === "choices")).toHaveLength(1);

    // Answering (sending the answers or typing your own) clears it.
    state = chatReducer(state, { type: "user_sent", id: "u2", text: "A character; Cute cartoon" });
    expect(state.items.some((item) => item.type === "choices")).toBe(false);

    // A turn with no questions clears any card still shown.
    state = chatReducer(state, {
      type: "choices_proposed",
      questions: [{ question: null, options: ["X", "Y"], recommended: 0 }],
    });
    state = chatReducer(state, { type: "choices_proposed", questions: [] });
    expect(state.items.some((item) => item.type === "choices")).toBe(false);
  });

  it("keeps the brief pinned last below the question card", () => {
    let state: ChatState = chatReducer(initialChatState, {
      type: "user_sent",
      id: "u1",
      text: "hi",
    });
    state = chatReducer(state, { type: "token", text: "What style?" });
    state = chatReducer(state, { type: "reply_ended" });
    state = chatReducer(state, {
      type: "choices_proposed",
      questions: [{ question: "What style?", options: ["A", "B"], recommended: 0 }],
    });
    state = chatReducer(state, {
      type: "brief_proposed",
      brief: {
        title: "Cat",
        intendedUse: "",
        mustHaves: [],
        preferences: [],
        style: "",
        materials: [],
        polygonTarget: null,
      },
    });
    const order = orderForDisplay(state.items).map((item) => item.type);
    expect(order[order.length - 1]).toBe("brief");
    expect(order.indexOf("choices")).toBeLessThan(order.length - 1);
  });
});

describe("job history, cancellation and time ordering", () => {
  it("shows a cancelled job neutrally, never as a red failure", () => {
    let state: ChatState = chatReducer(initialChatState, {
      type: "delivery",
      event: {
        conversationId: "ws",
        jobId: "job-1",
        kind: { kind: "jobStarted", stage: "3D generation running in background" },
      },
    });
    state = chatReducer(state, {
      type: "delivery",
      event: {
        conversationId: "ws",
        jobId: "job-1",
        kind: {
          kind: "error",
          message: "That generation was cancelled, so nothing from it will appear later.",
        },
      },
    });
    const job = state.items.find((item) => item.type === "job");
    expect(job?.type === "job" && job.cancelled).toBe(true);
    expect(job?.type === "job" && job.error).toBeNull();
    expect(job?.type === "job" && job.done).toBe(true);
  });

  it("marks an interrupted job so the card can say so and offer a retry", () => {
    let state: ChatState = chatReducer(initialChatState, {
      type: "delivery",
      event: {
        conversationId: "ws",
        jobId: "job-2",
        kind: { kind: "jobStarted", stage: "Generation interrupted" },
      },
    });
    state = chatReducer(state, {
      type: "delivery",
      event: {
        conversationId: "ws",
        jobId: "job-2",
        kind: {
          kind: "error",
          message:
            "That model was interrupted when Molly closed, so nothing from it was saved. Press Make it again to retry.",
        },
      },
    });
    const job = state.items.find((item) => item.type === "job");
    expect(job?.type === "job" && job.interrupted).toBe(true);
    expect(job?.type === "job" && job.cancelled).toBeUndefined();
    expect(job?.type === "job" && job.error).toBeNull();
  });

  it("places restored picture cards where they were made, not all after the messages", () => {
    let state: ChatState = chatReducer(initialChatState, {
      type: "history_loaded",
      messages: [
        { id: "m1", role: "user", content: "first", createdAtMs: 1000 },
        { id: "m2", role: "assistant", content: "reply", createdAtMs: 2000 },
        { id: "m3", role: "user", content: "second", createdAtMs: 4000 },
        { id: "m4", role: "assistant", content: "later reply", createdAtMs: 5000 },
      ],
    });
    state = chatReducer(state, {
      type: "cards_loaded",
      cards: [
        {
          cardId: "card-1",
          versionId: "v1",
          state: "ready",
          stage: "Reference image ready",
          percent: null,
          versions: ["v1"],
          approvedVersionId: null,
          error: null,
          createdAtMs: 3000,
        },
      ],
    });
    const order = state.items.map((item) => {
      if (item.type === "imageCard") return "card";
      if (item.type === "user") return `u:${item.text}`;
      if (item.type === "assistant") return `a:${item.text}`;
      return item.type;
    });
    expect(order).toEqual(["u:first", "a:reply", "card", "u:second", "a:later reply"]);
  });

  it("restores a streaming reply and keeps appending to the same bubble", () => {
    let state: ChatState = chatReducer(initialChatState, {
      type: "live_reply_restored",
      text: "The chest has a domed lid and ",
    });
    expect(state.replyStreaming).toBe(true);
    state = chatReducer(state, { type: "token", text: "brass corners." });
    const replies = state.items.filter((item) => item.type === "assistant");
    expect(replies).toHaveLength(1);
    expect(replies[0]?.type === "assistant" && replies[0].text).toBe(
      "The chest has a domed lid and brass corners.",
    );
  });

  it("dismisses the question card when asked to clear it", () => {
    let state: ChatState = chatReducer(initialChatState, {
      type: "choices_proposed",
      questions: [{ question: "Size?", options: ["Small", "Large"], recommended: 1 }],
    });
    expect(state.items.some((item) => item.type === "choices")).toBe(true);
    state = chatReducer(state, { type: "choices_cleared" });
    expect(state.items.some((item) => item.type === "choices")).toBe(false);
  });
});

describe("cancelling a picture", () => {
  const creating = (versionId?: string) => {
    let s = initialChatState;
    if (versionId) {
      s = chatReducer(s, {
        type: "delivery",
        event: { conversationId: "w", cardId: "c", kind: { kind: "cardMoved", versionId } },
        imageDataUrl: "data:old",
      });
      s = chatReducer(s, { type: "image_approved", versionId });
    }
    return chatReducer(s, {
      type: "delivery",
      event: { conversationId: "w", cardId: "c", kind: { kind: "cardStarted", stage: "Making" } },
    });
  };
  const cardOf = (s: typeof initialChatState) => {
    const item = s.items.find((i) => i.type === "imageCard");
    if (item?.type !== "imageCard") throw new Error("no card");
    return item.card;
  };

  it("settles a first picture as cancelled, not failed", () => {
    const s = chatReducer(creating(), {
      type: "image_cancelled",
      card: { id: "c", state: "cancelled", stage: "Picture cancelled", versionId: null },
    });
    expect(cardOf(s)).toMatchObject({ state: "cancelled", error: null, versionId: null });
    expect(hasWorkInFlight(s)).toBe(false);
  });

  it("goes back to the earlier picture and keeps its approval", () => {
    const s = chatReducer(creating("v1"), {
      type: "image_cancelled",
      card: { id: "c", state: "ready", stage: "Change cancelled", versionId: "v1" },
    });
    expect(cardOf(s)).toMatchObject({
      state: "ready",
      versionId: "v1",
      approvedVersionId: "v1",
      imageDataUrl: "data:old",
    });
  });

  it("leaves a picture that finished first to its own delivery", () => {
    const before = creating("v1");
    const s = chatReducer(before, {
      type: "image_cancelled",
      card: { id: "c", state: "ready", stage: "Reference image ready", versionId: "v2" },
    });
    expect(cardOf(s)).toEqual(cardOf(before));
  });

  it("ignores progress and older store reads that arrive afterwards", () => {
    const start = creating();
    const readSeq = start.eventSeq;
    let s = chatReducer(start, {
      type: "image_cancelled",
      card: { id: "c", state: "cancelled", stage: "Picture cancelled", versionId: null },
    });
    s = chatReducer(s, {
      type: "delivery",
      event: { conversationId: "w", cardId: "c", kind: { kind: "progress", stage: "Late", percent: 80 } },
    });
    s = chatReducer(s, {
      type: "cards_synced",
      readSeq,
      cards: [
        {
          cardId: "c", versionId: null, state: "creating", stage: "Making", percent: 10,
          versions: [], approvedVersionId: null, error: null,
        },
      ],
    });
    expect(cardOf(s)).toMatchObject({ state: "cancelled", stage: "Picture cancelled" });
  });

  it("reads every stored card state, and treats an unknown one as in progress", () => {
    expect(["ready", "failed", "cancelled", "creating", "odd"].map(imageCardState)).toEqual([
      "ready", "failed", "cancelled", "creating", "creating",
    ]);
  });
});

describe("reopening a chat", () => {
  it("shows Molly thinking, not an empty bubble, before her first word", () => {
    const s = chatReducer(initialChatState, { type: "live_reply_restored", text: "" });
    expect(s).toMatchObject({ replyStreaming: true, activeReplyId: null, items: [] });
    const next = chatReducer(s, { type: "token", text: "Hello" });
    expect(next.items).toHaveLength(1);
  });

  it("puts restored model cards where they happened", () => {
    let s = chatReducer(initialChatState, {
      type: "history_loaded",
      messages: [
        { id: "m1", role: "user", content: "one", createdAtMs: 1 },
        { id: "m2", role: "user", content: "two", createdAtMs: 9 },
      ],
    });
    for (const jobId of ["late", "early"]) {
      s = chatReducer(s, {
        type: "delivery",
        event: { conversationId: "w", jobId, kind: { kind: "jobStarted", stage: "x" } },
      });
    }
    s = chatReducer(s, { type: "jobs_placed", createdAt: { late: 10, early: 5 } });
    expect(s.items.map((i) => ("id" in i ? i.id : ""))).toEqual(["m1", "early", "m2", "late"]);
  });

  it("knows whether the newest model attempt still stands", () => {
    const job = (s: typeof initialChatState, jobId: string) =>
      chatReducer(s, {
        type: "delivery",
        event: { conversationId: "w", jobId, kind: { kind: "jobStarted", stage: "x" } },
      });
    const failed = chatReducer(job(initialChatState, "a"), {
      type: "delivery",
      event: { conversationId: "w", jobId: "a", kind: { kind: "error", message: "That service was busy." } },
    });
    expect(lastJobFellThrough(failed.items)).toBe(true);
    expect(lastJobFellThrough(job(failed, "b").items)).toBe(false);
    expect(lastJobFellThrough([])).toBe(false);
  });
});

describe("a reply finished while its chat was away", () => {
  const user = { role: "user", content: "q" };
  const reply = (content: string) => ({ role: "assistant", content });
  it("is restored only when the store does not have it yet", () => {
    expect(liveReplyNeedsRestoring({ text: "half", streaming: true }, [user])).toBe(true);
    expect(liveReplyNeedsRestoring({ text: "done", streaming: false }, [user])).toBe(true);
    expect(liveReplyNeedsRestoring({ text: "done", streaming: false }, [user, reply("done")])).toBe(false);
    expect(liveReplyNeedsRestoring({ text: "", streaming: false }, [user])).toBe(false);
    // The previous turn happened to say the same words.
    expect(liveReplyNeedsRestoring({ text: "Hi!", streaming: true }, [user, reply("Hi!"), user])).toBe(true);
    // Not a word yet: Molly is still thinking.
    expect(liveReplyNeedsRestoring({ text: "", streaming: true }, [user])).toBe(true);
  });
});

describe("pictureInProgress", () => {
  it("is true from the moment a picture card starts until it is ready", () => {
    expect(pictureInProgress(initialChatState.items)).toBe(false);
    const started = chatReducer(initialChatState, { type: "delivery", event: cardStarted("c1") });
    expect(pictureInProgress(started.items)).toBe(true);
    const ready = chatReducer(started, { type: "delivery", event: cardMoved("c1", "v1") });
    expect(pictureInProgress(ready.items)).toBe(false);
  });
});
