import { useEffect, useRef } from "react";

export interface QuestionStep {
  question: string | null;
  options: string[];
  recommended: number | null;
}

interface Props {
  questions: QuestionStep[];
  /** Which question of the set is showing (0-based). */
  index: number;
  /** The option picked on this step, or null. */
  selected: number | null;
  onSelect: (optionIndex: number) => void;
  /** Text typed in the composer: a typed answer counts as this step's answer. */
  typedAnswer: string;
  onNext: () => void;
  /** Go back to the previous question (shown after the first step). */
  onBack?: () => void;
  /** Leave this question unanswered and move on. */
  onSkip?: () => void;
}

/**
 * Molly's question card (Claude/ChatGPT-style ask-user card), docked
 * onto the composer: up to four questions asked together, one step at
 * a time ("Question 1 of N"), each with selectable answers (radio
 * mark, recommended tagged, numbered keys) and Next / Send answers.
 * Your own answer is typed in the composer below — typing enables
 * Next just like picking an option does. State lives in the caller so
 * the composer and the card advance together.
 *
 * Number keys 1 to 9 pick an option and Enter confirms the step,
 * unless focus is in a text field (where those keys are the typed
 * answer) or on a button (where Enter is that button's own action).
 */
export default function QuestionCard({
  questions,
  index,
  selected,
  onSelect,
  typedAnswer,
  onNext,
  onBack,
  onSkip,
}: Props) {
  const current = questions[index];
  const isLast = index === questions.length - 1;
  const typed = typedAnswer.trim();
  const hasAnswer = selected !== null || typed.length > 0;

  // Latest values for the window key listener, so it never closes
  // over a stale step or answer.
  const latestRef = useRef({ current, hasAnswer, onSelect, onNext });
  latestRef.current = { current, hasAnswer, onSelect, onNext };

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.ctrlKey || event.metaKey || event.altKey) return;
      const target = event.target as HTMLElement | null;
      // Typing in a field is the typed answer; leave it alone.
      if (
        target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.tagName === "SELECT" ||
          target.isContentEditable)
      ) {
        return;
      }
      const step = latestRef.current.current;
      if (!step) return;
      const digit = Number(event.key);
      if (
        event.key.length === 1 &&
        Number.isInteger(digit) &&
        digit >= 1 &&
        digit <= Math.min(step.options.length, 9)
      ) {
        event.preventDefault();
        latestRef.current.onSelect(digit - 1);
        return;
      }
      if (event.key === "Enter" && target?.tagName !== "BUTTON") {
        if (latestRef.current.hasAnswer) {
          event.preventDefault();
          latestRef.current.onNext();
        }
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  if (!current) return null;

  return (
    <div className="question-card question-card-docked" role="group" aria-label="Questions from Molly">
      {questions.length > 1 ? (
        <span className="question-step">
          Question {index + 1} of {questions.length}
        </span>
      ) : null}
      <p className="question-card-title">{current.question ?? "Pick an answer"}</p>
      <div className="question-options" role="radiogroup" aria-label="Suggested answers">
        {current.options.map((option, optionIndex) => {
          const checked = selected === optionIndex && typed.length === 0;
          return (
            <button
              key={`${index}-${optionIndex}-${option}`}
              type="button"
              role="radio"
              aria-checked={checked}
              className={checked ? "question-option selected" : "question-option"}
              onClick={() => onSelect(optionIndex)}
            >
              <span className="question-radio" aria-hidden="true" />
              <span className="question-option-body">
                <span className="question-option-label">{option}</span>
                {current.recommended === optionIndex ? (
                  <span className="question-option-note">Recommended</span>
                ) : null}
              </span>
              <span className="question-option-key" aria-hidden="true">
                {optionIndex + 1}
              </span>
            </button>
          );
        })}
      </div>
      <div className="question-card-footer">
        {onBack && index > 0 ? (
          <button type="button" className="btn btn-ghost question-back" onClick={onBack}>
            Back
          </button>
        ) : null}
        <button
          type="button"
          className="btn btn-primary question-next"
          disabled={!hasAnswer}
          onClick={onNext}
        >
          {isLast ? (questions.length > 1 ? "Send answers" : "Send") : "Next"}
        </button>
        {onSkip ? (
          <button type="button" className="btn btn-ghost question-skip" onClick={onSkip}>
            Skip
          </button>
        ) : null}
      </div>
    </div>
  );
}
