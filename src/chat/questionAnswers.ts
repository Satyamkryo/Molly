/** Sets Molly's question apart from the user's answer in one line. The
 *  core reads only what follows it as the user's own words (see
 *  `own_words` in roles.rs), so the two must stay the same. */
const MARK = " → ";

/**
 * The message sent for a finished question card: one line per answer,
 * each with its question ("What size? → Large") so Molly knows which
 * answer is which. Skipped questions are left out; empty when nothing
 * was answered.
 */
export function answersMessage(
  questions: { question: string | null }[],
  answers: (string | null)[],
): string {
  return questions
    .map((q, i) => {
      const answer = answers[i];
      if (!answer) return null;
      const question = (q.question ?? "").replace(/[→\s]+/g, " ").trim();
      if (!question) return answer;
      return `${question}${/[?:]$/.test(question) ? "" : ":"}${MARK}${answer}`;
    })
    .filter((line): line is string => line !== null)
    .join("\n");
}
