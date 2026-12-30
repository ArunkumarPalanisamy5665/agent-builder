import React, { useEffect, useMemo, useRef, useState } from 'react';

type Mode = 'plan' | 'ask' | 'auto';

interface ChatItem {
  id: string;
  kind: 'user' | 'assistant' | 'tool' | 'diff' | 'error';
  title?: string;
  text: string;
}

interface ApprovalReq {
  id: string;
  reason: string;
  category: string;
  diff?: string | null;
}

interface UsageStats {
  provider: string;
  model: string;
  steps: number;
  elapsed_secs: number;
  prompt_tokens: number;
  completion_tokens: number;
  total_tokens: number;
  estimated: boolean;
  compacted: number;
}

interface SubTaskItem {
  id: string;
  title: string;
  status: 'queued' | 'running' | 'passed' | 'failed' | 'conflict';
  detail: string;
}

interface SnapshotItem {
  id: string;
  created_at: string;
  target_path: string;
  existed_before: boolean;
}

interface ProjectOption {
  name: string;
  path: string;
  active: boolean;
}

interface StatusPayload {
  project_root: string;
  mode: Mode;
  running: boolean;
  mock_mode: boolean;
  snapshots_count: number;
  index_stats?: { total_files: number; total_symbols: number } | null;
  providers: { id: string; enabled: boolean; configured: boolean; verification_mode: string }[];
  models: { provider_id: string; model_id: string; free_status: string; cooldown_until?: string | null }[];
}

function renderDiffLines(diff: string) {
  return diff.split('\n').map((line, i) => {
    let cls = '';
    if (line.startsWith('+++') || line.startsWith('---') || line.startsWith('@@')) cls = 'diff-hdr';
    else if (line.startsWith('+')) cls = 'diff-add';
    else if (line.startsWith('-')) cls = 'diff-del';
    return (
      <div key={i} className={cls}>
        {line || ' '}
      </div>
    );
  });
}

export default function App() {
  const initialToken = useMemo(() => {
    const params = new URLSearchParams(window.location.search);
    return params.get('token') || '';
  }, []);

  const [token, setToken] = useState(initialToken);
  const [tokenInput, setTokenInput] = useState(initialToken);
  const [status, setStatus] = useState<StatusPayload | null>(null);
  const [connected, setConnected] = useState(false);
  const [authError, setAuthError] = useState('');
  const [items, setItems] = useState<ChatItem[]>([]);
  const [prompt, setPrompt] = useState('');
  const [approval, setApproval] = useState<ApprovalReq | null>(null);
  const [usage, setUsage] = useState<UsageStats | null>(null);
  const [snapshots, setSnapshots] = useState<SnapshotItem[]>([]);
  const [running, setRunning] = useState(false);
  const [mode, setMode] = useState<Mode>('ask');
  const [selectedModel, setSelectedModel] = useState<string>('');
  const [subtasks, setSubtasks] = useState<SubTaskItem[]>([]);
  const [projects, setProjects] = useState<ProjectOption[]>([]);
  const endRef = useRef<HTMLDivElement>(null);

  const authHeaders = useMemo(
    () => ({ Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' }),
    [token]
  );

  const refreshStatus = async (tok = token) => {
    if (!tok) return;
    try {
      const res = await fetch('/api/status', {
        headers: { Authorization: `Bearer ${tok}` },
      });
      if (!res.ok) {
        setAuthError(`Auth failed (${res.status}). Check your token.`);
        setStatus(null);
        return;
      }
      const data: StatusPayload = await res.json();
      setAuthError('');
      setStatus(data);
      setMode(data.mode);
      setRunning(data.running);
      const sRes = await fetch('/api/snapshots', {
        headers: { Authorization: `Bearer ${tok}` },
      });
      if (sRes.ok) {
        const sData = await sRes.json();
        setSnapshots(sData.snapshots || []);
      }
      const hRes = await fetch('/api/history', {
        headers: { Authorization: `Bearer ${tok}` },
      });
      if (hRes.ok) {
        const hData = await hRes.json();
        if (Array.isArray(hData.history) && hData.history.length > 0) {
          setItems((prev) => (prev.length === 0 ? hData.history : prev));
        }
      }
      const pRes = await fetch('/api/projects', {
        headers: { Authorization: `Bearer ${tok}` },
      });
      if (pRes.ok) {
        const pData = await pRes.json();
        setProjects(pData.projects || []);
      }
    } catch {
      setAuthError('Cannot reach master-agent backend on 127.0.0.1.');
    }
  };

  useEffect(() => {
    if (!token) return;
    refreshStatus(token);
    const wsProto = window.location.protocol === 'https:' ? 'wss' : 'ws';
    const ws = new WebSocket(`${wsProto}://${window.location.host}/ws?token=${encodeURIComponent(token)}`);
    ws.onopen = () => setConnected(true);
    ws.onclose = () => setConnected(false);
    ws.onmessage = (evt) => {
      const msg = JSON.parse(evt.data);
      switch (msg.type) {
        case 'status':
          setRunning(Boolean(msg.running));
          if (msg.mode === 'plan' || msg.mode === 'ask' || msg.mode === 'auto') {
            setMode(msg.mode);
          }
          if (msg.message) {
            setItems((prev) => [...prev, { id: crypto.randomUUID(), kind: 'tool', title: 'status', text: msg.message }]);
          }
          break;
        case 'token_delta':
          setItems((prev) => {
            const last = prev[prev.length - 1];
            if (last && last.kind === 'assistant') {
              return [...prev.slice(0, -1), { ...last, text: last.text + msg.text }];
            }
            return [...prev, { id: crypto.randomUUID(), kind: 'assistant', text: msg.text }];
          });
          break;
        case 'tool_start':
          setItems((prev) => [
            ...prev,
            { id: crypto.randomUUID(), kind: 'tool', title: `tool: ${msg.name}`, text: `Running ${msg.name} ${msg.summary}` },
          ]);
          break;
        case 'tool_end':
          setItems((prev) => [
            ...prev,
            { id: crypto.randomUUID(), kind: 'tool', title: `done: ${msg.name}`, text: msg.output },
          ]);
          refreshStatus(token);
          break;
        case 'diff':
          setItems((prev) => [
            ...prev,
            { id: crypto.randomUUID(), kind: 'diff', title: msg.path, text: msg.diff },
          ]);
          break;
        case 'approval_required':
          setApproval({ id: msg.id, reason: msg.reason, category: msg.category, diff: msg.diff });
          break;
        case 'sub_task_update':
          setSubtasks((prev) => {
            const idx = prev.findIndex((s) => s.id === msg.id);
            const nextItem: SubTaskItem = {
              id: msg.id,
              title: msg.title,
              status: msg.status,
              detail: msg.detail || '',
            };
            if (idx === -1) return [...prev, nextItem];
            const copy = [...prev];
            copy[idx] = nextItem;
            return copy;
          });
          break;
        case 'usage':
          setUsage(msg);
          break;
        case 'error':
          setItems((prev) => [...prev, { id: crypto.randomUUID(), kind: 'error', text: msg.message }]);
          break;
      }
    };
    return () => ws.close();
  }, [token]);

  useEffect(() => {
    endRef.current?.scrollIntoView({ behavior: 'smooth' });
  }, [items, approval]);

  const sendChat = async (e: React.FormEvent) => {
    e.preventDefault();
    const p = prompt.trim();
    if (!p || running) return;
    setItems((prev) => [...prev, { id: crypto.randomUUID(), kind: 'user', text: p }]);
    setPrompt('');
    const res = await fetch('/api/chat', {
      method: 'POST',
      headers: authHeaders,
      body: JSON.stringify({
        prompt: p,
        model: selectedModel || undefined,
      }),
    });
    if (!res.ok) {
      const err = await res.json().catch(() => ({ error: 'Request failed' }));
      setItems((prev) => [...prev, { id: crypto.randomUUID(), kind: 'error', text: err.error || 'Chat failed' }]);
    }
  };

  const stopTurn = async () => {
    await fetch('/api/stop', { method: 'POST', headers: authHeaders });
    setApproval(null);
  };

  const clearHistory = async () => {
    await fetch('/api/clear', { method: 'POST', headers: authHeaders });
    setItems([]);
    setSubtasks([]);
  };

  const selectProject = async (path: string) => {
    if (!path || running) return;
    const res = await fetch('/api/project', {
      method: 'POST',
      headers: authHeaders,
      body: JSON.stringify({ path }),
    });
    const data = await res.json();
    if (!res.ok) {
      setItems((prev) => [...prev, { id: crypto.randomUUID(), kind: 'error', text: data.error || 'Switch failed' }]);
      return;
    }
    setItems([]);
    setSubtasks([]);
    setApproval(null);
    await refreshStatus(token);
  };

  const runPlan = async () => {
    const p = prompt.trim();
    if (!p || running) return;
    setSubtasks([]);
    setItems((prev) => [...prev, { id: crypto.randomUUID(), kind: 'user', text: `[plan] ${p}` }]);
    setPrompt('');
    const res = await fetch('/api/orchestrate', {
      method: 'POST',
      headers: authHeaders,
      body: JSON.stringify({ task: p, model: selectedModel || undefined }),
    });
    if (!res.ok) {
      const err = await res.json().catch(() => ({ error: 'Orchestrate failed' }));
      setItems((prev) => [...prev, { id: crypto.randomUUID(), kind: 'error', text: err.error || 'Orchestrate failed' }]);
    }
  };

  const switchMode = async (m: Mode) => {
    setMode(m);
    await fetch('/api/mode', {
      method: 'POST',
      headers: authHeaders,
      body: JSON.stringify({ mode: m }),
    });
  };

  const decideApproval = async (approved: boolean) => {
    if (!approval) return;
    await fetch('/api/approve', {
      method: 'POST',
      headers: authHeaders,
      body: JSON.stringify({ id: approval.id, approved }),
    });
    setApproval(null);
  };

  const rollback = async (id?: string) => {
    const res = await fetch('/api/rollback', {
      method: 'POST',
      headers: authHeaders,
      body: JSON.stringify({ id }),
    });
    const data = await res.json();
    if (!res.ok) {
      setItems((prev) => [...prev, { id: crypto.randomUUID(), kind: 'error', text: data.error || 'Rollback failed' }]);
    } else {
      refreshStatus(token);
    }
  };

  if (!token || !status) {
    return (
      <div className="token-gate">
        <div className="card" style={{ maxWidth: 460, width: '100%' }}>
          <h3>master-agent v1 — Localhost Auth</h3>
          <p style={{ fontSize: 13, color: 'var(--muted)' }}>
            Paste the session token printed by <code>master-agent serve</code> (or open the full URL with <code>?token=...</code>).
          </p>
          {authError && <div className="msg error" style={{ marginBottom: 10 }}>{authError}</div>}
          <div style={{ display: 'flex', gap: 8 }}>
            <input
              style={{ flex: 1, background: 'var(--bg)', color: 'var(--text)', border: '1px solid var(--border)', borderRadius: 8, padding: '8px 10px' }}
              value={tokenInput}
              onChange={(e) => setTokenInput(e.target.value)}
              placeholder="Paste session token..."
            />
            <button className="primary" onClick={() => setToken(tokenInput.trim())}>Connect</button>
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className="layout">
      <header className="topbar">
        <div className="brand">
          <span>master-agent</span>
          <span className="badge">v1</span>
          {status.mock_mode && <span className="badge mock">MOCK · 0 QUOTA</span>}
          <span className={`badge ${connected ? 'ok' : 'err'}`}>{connected ? 'WS LIVE' : 'DISCONNECTED'}</span>
        </div>
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <select
            value={status.project_root}
            onChange={(e) => selectProject(e.target.value)}
            disabled={running}
            title={status.project_root}
            style={{
              background: 'var(--bg)',
              color: 'var(--text)',
              border: '1px solid var(--border)',
              borderRadius: 8,
              padding: '5px 8px',
              fontSize: 12,
              maxWidth: 200,
            }}
          >
            {!projects.some((p) => p.path === status.project_root) && (
              <option value={status.project_root}>
                {status.project_root.split('/').pop() || status.project_root}
              </option>
            )}
            {projects.map((p) => (
              <option key={p.path} value={p.path}>
                📁 {p.name}
              </option>
            ))}
          </select>
          <select
            value={selectedModel}
            onChange={(e) => setSelectedModel(e.target.value)}
            style={{
              background: 'var(--bg)',
              color: 'var(--text)',
              border: '1px solid var(--border)',
              borderRadius: 8,
              padding: '5px 8px',
              fontSize: 12,
              maxWidth: 220,
            }}
          >
            <option value="">Auto (router)</option>
            {status.models.map((m) => (
              <option key={`${m.provider_id}:${m.model_id}`} value={m.model_id}>
                {m.provider_id}:{m.model_id}{m.cooldown_until ? ' (cooldown)' : ''}
              </option>
            ))}
          </select>
          <button className="secondary" style={{ padding: '5px 10px', fontSize: 12 }} onClick={clearHistory} disabled={running}>
            Clear
          </button>
          <div className="mode-group">
            {(['plan', 'ask', 'auto'] as Mode[]).map((m) => (
              <button key={m} className={`mode-btn ${mode === m ? 'active' : ''}`} onClick={() => switchMode(m)}>
                {m}
              </button>
            ))}
          </div>
        </div>
      </header>

      <main className="main">
        <div className="messages">
          {items.length === 0 && (
            <div className="msg tool">
              Ready on <span className="mono">{status.project_root}</span>.
              {status.mock_mode ? ' Try: "edit demo note" or "delete demo note" to test diff + approve/deny.' : ''}
            </div>
          )}
          {items.map((item) =>
            item.kind === 'diff' ? (
              <div key={item.id} className="diff-box">
                <div className="diff-hdr" style={{ marginBottom: 4 }}>{item.title}</div>
                {renderDiffLines(item.text)}
              </div>
            ) : (
              <div key={item.id} className={`msg ${item.kind}`}>
                {item.title && <div style={{ fontWeight: 600, marginBottom: 4, color: 'var(--text)' }}>{item.title}</div>}
                {item.text}
              </div>
            )
          )}
          <div ref={endRef} />
        </div>

        {approval && (
          <div className="approval-card">
            <div style={{ fontSize: 13, whiteSpace: 'pre-wrap' }}>
              <strong>Approval Required ({approval.category}):</strong>{'\n'}{approval.reason}
            </div>
            {approval.diff && <div className="diff-box">{renderDiffLines(approval.diff)}</div>}
            <div className="approval-actions">
              <button className="primary" onClick={() => decideApproval(true)}>Approve</button>
              <button className="danger" onClick={() => decideApproval(false)}>Deny</button>
            </div>
          </div>
        )}

        <form className="composer" onSubmit={sendChat}>
          <input
            value={prompt}
            onChange={(e) => setPrompt(e.target.value)}
            placeholder={running ? 'Agent is running...' : 'Ask master-agent to inspect or fix code...'}
            disabled={running}
          />
          {running ? (
            <button type="button" className="danger" onClick={stopTurn}>Stop</button>
          ) : (
            <>
              <button type="button" className="secondary" disabled={!prompt.trim()} onClick={runPlan}>Plan</button>
              <button type="submit" className="primary" disabled={!prompt.trim()}>Send</button>
            </>
          )}
        </form>
      </main>

      <aside className="sidebar">
        {subtasks.length > 0 && (
          <div className="card">
            <h3>Subtasks ({subtasks.length})</h3>
            {subtasks.map((s) => (
              <div key={s.id} className="kv" style={{ alignItems: 'center', gap: 6 }}>
                <span className="mono" title={s.detail}>{s.id} · {s.title}</span>
                <span className={`badge ${s.status === 'passed' ? 'ok' : s.status === 'failed' || s.status === 'conflict' ? 'err' : s.status === 'running' ? 'mock' : ''}`}>
                  {s.status}
                </span>
              </div>
            ))}
          </div>
        )}
        <div className="card">
          <h3>Token Usage (Last Turn)</h3>
          {usage ? (
            <>
              <div className="kv"><span>Model</span><span className="mono">{usage.provider}:{usage.model}</span></div>
              <div className="kv"><span>Input / Output</span><span className="mono">{usage.prompt_tokens} / {usage.completion_tokens}</span></div>
              <div className="kv"><span>Total ({usage.estimated ? 'est' : 'api'})</span><span className="mono">{usage.total_tokens}</span></div>
              <div className="kv"><span>Steps / Time</span><span className="mono">{usage.steps} · {usage.elapsed_secs.toFixed(2)}s</span></div>
              <div className="kv"><span>Compacted</span><span className="mono">{usage.compacted}</span></div>
            </>
          ) : (
            <div style={{ fontSize: 12, color: 'var(--muted)' }}>No turns run yet.</div>
          )}
        </div>

        <div className="card">
          <h3>Model &amp; Quota Status</h3>
          {status.providers.map((p) => (
            <div key={p.id} className="kv">
              <span>{p.id}</span>
              <span className="mono">{!p.enabled ? 'off' : p.configured ? 'ready' : 'no key'}</span>
            </div>
          ))}
          <div className="kv" style={{ marginTop: 6, borderTop: '1px solid var(--border)', paddingTop: 6 }}>
            <span>Verified Free Models</span>
            <span className="mono">{status.models.length}</span>
          </div>
          {status.index_stats && (
            <div className="kv">
              <span>Symbol Index</span>
              <span className="mono">{status.index_stats.total_symbols} syms</span>
            </div>
          )}
        </div>

        <div className="card">
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 6 }}>
            <h3 style={{ margin: 0 }}>Snapshots ({snapshots.length})</h3>
            <button className="secondary" style={{ padding: '4px 8px', fontSize: 11 }} onClick={() => rollback()} disabled={snapshots.length === 0}>
              Rollback Latest
            </button>
          </div>
          {snapshots.length === 0 ? (
            <div style={{ fontSize: 12, color: 'var(--muted)' }}>No snapshots yet.</div>
          ) : (
            snapshots.slice(0, 6).map((s) => (
              <div key={s.id} className="snap-row">
                <span className="mono" title={s.target_path}>{s.id.slice(0, 8)} · {s.target_path.split('/').pop()}</span>
                <button className="secondary" style={{ padding: '2px 7px', fontSize: 11 }} onClick={() => rollback(s.id)}>Undo</button>
              </div>
            ))
          )}
        </div>
      </aside>
    </div>
  );
}
