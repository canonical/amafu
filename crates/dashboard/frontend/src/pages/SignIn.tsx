import { Button, Card, Form, Input, Notification, Spinner } from "@canonical/react-components";
import { useEffect, useState } from "react";
import type { FormEvent, ReactNode } from "react";

import { call, describeFailure } from "../cluster/client";
import { useSession } from "../session";

interface SignInOptions {
  local: boolean;
  needs_setup: boolean;
  fallback: boolean;
  oidc_issuer?: string;
}

type Mode = "password" | "token";

function useSubmission(action: () => Promise<void>) {
  const [problem, setProblem] = useState<string | null>(null);
  const [isBusy, setBusy] = useState(false);
  const submitted = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setProblem(null);
    try {
      await action();
    } catch (failure) {
      setProblem(describeFailure(failure));
    } finally {
      setBusy(false);
    }
  };
  return { problem, isBusy, submitted };
}

function Problem({ problem, title }: { problem: string | null; title: string }) {
  return problem ? (
    <Notification severity="negative" title={title}>
      {problem}
    </Notification>
  ) : null;
}

function SetUp() {
  const { setUp } = useSession();
  const [code, setCode] = useState("");
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [repeated, setRepeated] = useState("");
  const { problem, isBusy, submitted } = useSubmission(async () => {
    if (password !== repeated) {
      throw new Error("The two passwords differ.");
    }
    await setUp(code, username, password);
  });
  return (
    <>
      <h1 className="p-heading--3">Create the administrator</h1>
      <p className="u-text--muted">
        No account exists yet. The first core member's console shows a setup code; it works once.
      </p>
      <Problem problem={problem} title="Not created" />
      <Form onSubmit={submitted}>
        <Input id="code" label="Setup code" type="text" autoComplete="off" required value={code}
          placeholder="R7QK-M2TX-D9HF" onChange={(event) => setCode(event.target.value)} />
        <Input id="username" label="Username" type="text" autoComplete="username" required value={username}
          help="Lowercase letters, digits and hyphens." onChange={(event) => setUsername(event.target.value)} />
        <Input id="password" label="Password" type="password" autoComplete="new-password" required value={password}
          help="At least 12 characters." onChange={(event) => setPassword(event.target.value)} />
        <Input id="repeated" label="Password again" type="password" autoComplete="new-password" required
          value={repeated} onChange={(event) => setRepeated(event.target.value)} />
        <Button type="submit" appearance="positive" disabled={isBusy}>
          Create and sign in
        </Button>
      </Form>
    </>
  );
}

function PasswordSignIn({ options }: { options: SignInOptions }) {
  const { signInWithPassword } = useSession();
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const { problem, isBusy, submitted } = useSubmission(() => signInWithPassword(username, password));
  return (
    <>
      {options.fallback && (
        <Notification severity="caution" title="The identity provider is unreachable">
          Local administrators can sign in until it answers again. Every sign-in is recorded in the audit log.
        </Notification>
      )}
      <Problem problem={problem} title="Not signed in" />
      <Form onSubmit={submitted}>
        <Input id="username" label="Username" type="text" autoComplete="username" required value={username}
          onChange={(event) => setUsername(event.target.value)} />
        <Input id="password" label="Password" type="password" autoComplete="current-password" required
          value={password} onChange={(event) => setPassword(event.target.value)} />
        <Button type="submit" appearance="positive" disabled={isBusy}>
          Sign in
        </Button>
      </Form>
    </>
  );
}

function TokenSignIn() {
  const { signIn } = useSession();
  const [token, setToken] = useState("");
  const [project, setProject] = useState("");
  const { problem, isBusy, submitted } = useSubmission(() => signIn(token, project.trim() || null));
  return (
    <>
      <p className="u-text--muted">
        The dashboard forwards every request with your own token, so it can do only what you may.
      </p>
      <Problem problem={problem} title="Not signed in" />
      <Form onSubmit={submitted}>
        <Input id="token" label="Token" type="password" autoComplete="off" required value={token}
          onChange={(event) => setToken(event.target.value)} />
        <Input type="text" id="project" label="Project" help="Leave empty to use your token's own project."
          value={project} onChange={(event) => setProject(event.target.value)} />
        <Button type="submit" appearance="positive" disabled={isBusy}>
          Sign in
        </Button>
      </Form>
    </>
  );
}

function Frame({ children }: { children: ReactNode }) {
  return (
    <main className="sign-in">
      <Card className="sign-in__card">{children}</Card>
    </main>
  );
}

function returnedProblem(): string | null {
  return new URLSearchParams(window.location.search).get("sign-in-error");
}

function ProviderSignIn({ issuer }: { issuer: string }) {
  return (
    <div className="sign-in__provider">
      <a className="p-button--positive" href="/session/oidc/start">
        Sign in with your organisation
      </a>
      <p className="u-text--muted">Through {new URL(issuer).host}.</p>
    </div>
  );
}

export default function SignIn() {
  const [options, setOptions] = useState<SignInOptions | null>(null);
  const [mode, setMode] = useState<Mode>("password");
  const providerProblem = returnedProblem();

  useEffect(() => {
    call<SignInOptions>("GET", "/session/options")
      .then(setOptions)
      .catch(() => setOptions({ local: false, needs_setup: false, fallback: false }));
  }, []);

  if (!options) {
    return (
      <Frame>
        <Spinner text="Asking the cluster how to sign in…" />
      </Frame>
    );
  }
  if (options.needs_setup) {
    return (
      <Frame>
        <SetUp />
      </Frame>
    );
  }
  const showsPassword = options.local && mode === "password";
  return (
    <Frame>
      <h1 className="p-heading--3">Sign in to Amafu</h1>
      <Problem problem={providerProblem} title="Not signed in" />
      {options.oidc_issuer && !options.fallback && <ProviderSignIn issuer={options.oidc_issuer} />}
      {showsPassword ? <PasswordSignIn options={options} /> : <TokenSignIn />}
      {options.local && (
        <Button appearance="link" onClick={() => setMode(showsPassword ? "token" : "password")}>
          {showsPassword ? "Sign in with a token instead" : "Sign in with a username and password"}
        </Button>
      )}
    </Frame>
  );
}
