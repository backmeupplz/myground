import { sendFeedback } from "../utils/feedback";

/** *Send feedback* under the sign-in and setup screens, since that's where people get stuck. */
export function FeedbackLink() {
  return (
    <p class="mt-8 text-center">
      <button type="button" class="text-sm text-gray-500 hover:text-gray-300 underline-offset-2 hover:underline" onClick={sendFeedback}>
        Send feedback…
      </button>
    </p>
  );
}
