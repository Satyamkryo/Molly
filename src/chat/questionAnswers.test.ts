import { describe, expect, it } from "vitest";
import { answersMessage } from "./questionAnswers";

const q = (question: string | null) => ({ question });

describe("answers to Molly's questions", () => {
  it("keeps each answer with its question, marked apart from the user's words", () => {
    expect(
      answersMessage([q("What are you picturing?"), q("Pick a style")], ["A dragon", "Cartoon"]),
    ).toBe("What are you picturing? → A dragon\nPick a style: → Cartoon");
  });
  it("leaves out skipped questions", () => {
    expect(answersMessage([q("What size?"), q("Which style?")], [null, "Real"])).toBe(
      "Which style? → Real",
    );
    expect(answersMessage([q("What size?")], [null])).toBe("");
  });
  it("sends a bare answer when there was no question text", () => {
    expect(answersMessage([q(null)], ["Large"])).toBe("Large");
  });
  it("never lets a question spill past its own mark", () => {
    expect(answersMessage([q("Small → large,\nwhich?")], ["Small"])).toBe(
      "Small large, which? → Small",
    );
  });
});
