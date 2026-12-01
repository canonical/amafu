const ALPHABET = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const GROUP_LENGTH = 4;
const LENGTH = 12;
const PASSWORD_CONTEXT = "amafu-join/1:";

export interface JoinCode {
  code: string;
  invitation: string;
  passwordSha256: string;
}

async function sha256Hexadecimal(text: string): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
  return Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, "0")).join("");
}

export async function newJoinCode(): Promise<JoinCode> {
  const random = crypto.getRandomValues(new Uint8Array(LENGTH));
  const normalized = Array.from(random, (byte) => ALPHABET[byte % ALPHABET.length]).join("");
  const groups = normalized.match(new RegExp(`.{${GROUP_LENGTH}}`, "g")) ?? [];
  return {
    code: groups.join("-"),
    invitation: normalized.slice(0, GROUP_LENGTH).toLowerCase(),
    passwordSha256: await sha256Hexadecimal(PASSWORD_CONTEXT + normalized),
  };
}
