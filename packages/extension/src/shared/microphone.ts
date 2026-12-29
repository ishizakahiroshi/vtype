// Test the grant only on a user gesture. Recognition opens its own stream later.
export type GetUserMedia = (constraints: MediaStreamConstraints) => Promise<MediaStream>;

type MicrophoneResult = "granted" | "denied" | "missing" | "busy" | "unavailable";

export async function checkMicrophone(getUserMedia: GetUserMedia | undefined): Promise<MicrophoneResult> {
  if (!getUserMedia) return "unavailable";
  try {
    const stream = await getUserMedia({ audio: true });
    for (const track of stream.getTracks()) track.stop();
    return "granted";
  } catch (error) {
    switch ((error as { name?: unknown } | null)?.name) {
      case "NotAllowedError": return "denied";
      case "NotFoundError": return "missing";
      case "NotReadableError": return "busy";
      default: return "unavailable";
    }
  }
}
