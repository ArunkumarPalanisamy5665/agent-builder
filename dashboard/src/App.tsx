import React, { useEffect, useMemo, useRef, useState } from 'react';

type Mode = 'plan' | 'ask' | 'auto';
type LeftTab = 'files' | 'search' | 'git';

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

interface TreeNode {
  name: string;
  path: string;
  kind: 'file' | 'dir';
  children?: TreeNode[];
}

interface SymbolHit {
  file_path: string;
  name: string;
  kind: string;
  language: string;
  start_line: number;
  end_line: number;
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

function ToolCard({ title, text }: { title: string; text: string }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="tool-card">
      <div className="tool-card-hdr" onClick={() => setOpen((o) => !o)}>
        <span>{open ? '▾' : '▸'} {title}</span>
        <span style={{ fontSize: 10 }}>{open ? 'hide' : 'expand'}</span>
      </div>
      {open && <div className="tool-card-body">{text}</div>}
    </div>
  );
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

  // IDE Workspace state (Cursor / Antigravity style)
  const [leftTab, setLeftTab] = useState<LeftTab>('files');
  const [tree, setTree] = useState<TreeNode[]>([]);
  const [expandedDirs, setExpandedDirs] = useState<Record<string, boolean>>({});
  const [searchQ, setSearchQ] = useState('');
  const [symbolHits, setSymbolHits] = useState<SymbolHit[]>([]);
  const [textHits, setTextHits] = useState('');
  const [gitBranch, setGitBranch] = useState('');
  const [gitFiles, setGitFiles] = useState<{ status: string; path: string }[]>([]);
  const [viewer, setViewer] = useState<{ kind: 'file' | 'diff'; path: string; content: string } | null>(null);
  const endRef = useRef<HTMLDivElement>(null);

  const authHeaders = useMemo(
    () => ({ Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' }),
    [token]
  );

  const loadWorkspace = async (tok = token) => {
    if (!tok) return;
    const hdr = { Authorization: `Bearer ${tok}` };
    const [tRes, gRes] = await Promise.all([
      fetch('/api/tree', { headers: hdr }),
      fetch('/api/git/status', { headers: hdr }),
    ]);
    if (tRes.ok) {
      const tData = await tRes.json();
      setTree(tData.tree || []);
    }
    if (gRes.ok) {
      const gData = await gRes.json();
      setGitBranch(gData.branch || '');
      setGitFiles(gData.files || []);
    }
  };

  const refreshStatus = async (tok = token) => {
    if (!tok) return;
    try {
      const res = await fetch('/api/status', { headers: { Authorization: `Bearer ${tok}` } });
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

      const [sRes, hRes, pRes] = await Promise.all([
        fetch('/api/snapshots', { headers: { Authorization: `Bearer ${tok}` } }),
        fetch('/api/history', { headers: { Authorization: `Bearer ${tok}` } }),
        fetch('/api/projects', { headers: { Authorization: `Bearer ${tok}` } }),
      ]);
      if (sRes.ok) setSnapshots((await sRes.json()).snapshots || []);
      if (hRes.ok) {
        const hData = await hRes.json();
        if (Array.isArray(hData.history) && hData.history.length > 0) {
          setItems((prev) => (prev.length === 0 ? hData.history : prev));
        }
      }
      if (pRes.ok) setProjects((await pRes.json()).projects || []);
      await loadWorkspace(tok);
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
          if (msg.mode === 'plan' || msg.mode === 'ask' || msg.mode === 'auto') setMode(msg.mode);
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
            { id: crypto.randomUUID(), kind: 'tool', title: `tool: ${msg.name} ${msg.summary}`, text: 'Running...' },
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
          setItems((prev) => [...prev, { id: crypto.randomUUID(), kind: 'diff', title: msg.path, text: msg.diff }]);
          setViewer({ kind: 'diff', path: msg.path, content: msg.diff });
          break;
        case 'approval_required':
          setApproval({ id: msg.id, reason: msg.reason, category: msg.category, diff: msg.diff });
          break;
        case 'sub_task_update':
          setSubtasks((prev) => {
            const idx = prev.findIndex((s) => s.id === msg.id);
            const nextItem: SubTaskItem = { id: msg.id, title: msg.title, status: msg.status, detail: msg.detail || '' };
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

  const openFile = async (path: string) => {
    const res = await fetch(`/api/file?path=${encodeURIComponent(path)}`, {
      headers: { Authorization: `Bearer ${token}` },
    });
    if (res.ok) {
      const data = await res.json();
      setViewer({ kind: 'file', path: data.path, content: data.content });
    }
  };

  const openGitDiff = async (path: string) => {
    const res = await fetch(`/api/git/diff?path=${encodeURIComponent(path)}`, {
      headers: { Authorization: `Bearer ${token}` },
    });
    if (res.ok) {
      const data = await res.json();
      setViewer({ kind: 'diff', path: path || 'all changes', content: data.diff || '(no diff)' });
    }
  };

  const runSearch = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!searchQ.trim()) return;
    const res = await fetch(`/api/search?q=${encodeURIComponent(searchQ.trim())}`, {
      headers: { Authorization: `Bearer ${token}` },
    });
    if (res.ok) {
      const data = await res.json();
      setSymbolHits(data.symbols || []);
      setTextHits(data.text || '');
    }
  };

  const mention = (ref: string) => {
    setPrompt((prev) => (prev ? `${prev} @${ref} ` : `@${ref} `));
  };

  const sendChat = async (e: React.FormEvent) => {
    e.preventDefault();
    const p = prompt.trim();
    if (!p || running) return;
    setItems((prev) => [...prev, { id: crypto.randomUUID(), kind: 'user', text: p }]);
    setPrompt('');
    const res = await fetch('/api/chat', {
      method: 'POST',
      headers: authHeaders,
      body: JSON.stringify({ prompt: p, model: selectedModel || undefined }),
    });
    if (!res.ok) {
      const err = await res.json().catch(() => ({ error: 'Request failed' }));
      setItems((prev) => [...prev, { id: crypto.randomUUID(), kind: 'error', text: err.error || 'Chat failed' }]);
    }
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
    setViewer(null);
    setExpandedDirs({});
    await refreshStatus(token);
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

  const renderTree = (nodes: TreeNode[], depth = 0) =>
    nodes.map((n) => {
      const isOpen = Boolean(expandedDirs[n.path]);
      return (
        <div key={n.path}>
          <div
            className={`tree-row ${n.kind === 'dir' ? 'dir' : ''}`}
            style={{ paddingLeft: 6 + depth * 12 }}
            onClick={() => {
              if (n.kind === 'dir') setExpandedDirs((prev) => ({ ...prev, [n.path]: !prev[n.path] }));
              else openFile(n.path);
            }}
          >
            <span className="tree-label">
              {n.kind === 'dir' ? (isOpen ? '▾ ' : '▸ ') : '  '}
              {n.name}
            </span>
            {n.kind === 'file' && (
              <button
                className="mention-btn"
                title={`Mention @${n.path} in chat`}
                onClick={(e) => {
                  e.stopPropagation();
                  mention(n.path);
                }}
              >
                @
              </button>
            )}
          </div>
          {n.kind === 'dir' && isOpen && n.children && renderTree(n.children, depth + 1)}
        </div>
      );
    });

  if (!token || !status) {
    return (
      <div className="token-gate">
        <div className="card" style={{ maxWidth: 460, width: '100%' }}>
          <h3>master-agent — Localhost Auth</h3>
          <p style={{ fontSize: 13, color: 'var(--muted)' }}>
            Paste the session token printed by <code>master-agent serve</code> (or open the full URL with <code>?token=...</code>).
          </p>
          {authError && <div className="msg error" style={{ marginBottom: 10 }}>{authError}</div>}
          <div style={{ display: 'flex', gap: 8 }}>
            <input className="search-input" value={tokenInput} onChange={(e) => setTokenInput(e.target.value)} placeholder="Paste session token..." />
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
          <span className="badge">IDE</span>
          {status.mock_mode && <span className="badge mock">MOCK · 0 QUOTA</span>}
          <span className={`badge ${connected ? 'ok' : 'err'}`}>{connected ? 'WS LIVE' : 'OFFLINE'}</span>
        </div>
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <select className="select-compact" value={status.project_root} onChange={(e) => selectProject(e.target.value)} disabled={running} title={status.project_root}>
            {!projects.some((p) => p.path === status.project_root) && (
              <option value={status.project_root}>{status.project_root.split('/').pop() || status.project_root}</option>
            )}
            {projects.map((p) => (
              <option key={p.path} value={p.path}>📁 {p.name}</option>
            ))}
          </select>
          <select className="select-compact" value={selectedModel} onChange={(e) => setSelectedModel(e.target.value)}>
            <option value="">Auto (router)</option>
            {status.models.map((m) => (
              <option key={`${m.provider_id}:${m.model_id}`} value={m.model_id}>
                {m.provider_id}:{m.model_id}{m.cooldown_until ? ' (cooldown)' : ''}
              </option>
            ))}
          </select>
          <button className="secondary" style={{ padding: '4px 9px', fontSize: 11.5 }} onClick={clearHistory} disabled={running}>Clear</button>
          <div className="mode-group">
            {(['plan', 'ask', 'auto'] as Mode[]).map((m) => (
              <button key={m} className={`mode-btn ${mode === m ? 'active' : ''}`} onClick={() => switchMode(m)}>{m}</button>
            ))}
          </div>
        </div>
      </header>

      <aside className="left-pane">
        <div className="pane-tabs">
          {(['files', 'search', 'git'] as LeftTab[]).map((t) => (
            <button key={t} className={`pane-tab ${leftTab === t ? 'active' : ''}`} onClick={() => setLeftTab(t)}>
              {t === 'files' ? 'Files' : t === 'search' ? 'Search' : `Git (${gitFiles.length})`}
            </button>
          ))}
        </div>
        <div className="pane-body">
          {leftTab === 'files' && renderTree(tree)}
          {leftTab === 'search' && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
              <form onSubmit={runSearch} style={{ display: 'flex', gap: 4 }}>
                <input className="search-input" value={searchQ} onChange={(e) => setSearchQ(e.target.value)} placeholder="Symbol or text..." />
                <button className="primary" style={{ padding: '6px 9px', fontSize: 11 }} type="submit">Go</button>
              </form>
              {symbolHits.length > 0 && (
                <div>
                  <div style={{ fontSize: 10, color: 'var(--muted)', marginBottom: 4 }}>SYMBOLS ({symbolHits.length})</div>
                  {symbolHits.map((s, i) => (
                    <div key={`${s.file_path}:${s.start_line}:${i}`} className="tree-row" onClick={() => openFile(s.file_path)}>
                      <span className="tree-label mono">{s.name} · {s.file_path.split('/').pop()}:{s.start_line}</span>
                      <button className="mention-btn" onClick={(e) => { e.stopPropagation(); mention(`${s.file_path}:${s.start_line}`); }}>@</button>
                    </div>
                  ))}
                </div>
              )}
              {textHits && <pre className="tool-card-body" style={{ maxHeight: 260, borderRadius: 6 }}>{textHits}</pre>}
            </div>
          )}
          {leftTab === 'git' && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
              <div className="kv"><span>Branch</span><span className="mono">{gitBranch || '-'}</span></div>
              <button className="secondary" style={{ fontSize: 11, padding: '4px 8px' }} onClick={() => openGitDiff('')}>View Full Diff</button>
              {gitFiles.length === 0 ? (
                <div style={{ color: 'var(--muted)', padding: '6px 2px' }}>Clean working tree.</div>
              ) : (
                gitFiles.map((f) => (
                  <div key={f.path} className="tree-row" onClick={() => openGitDiff(f.path)}>
                    <span className="tree-label mono">{f.status} {f.path}</span>
                  </div>
                ))
              )}
            </div>
          )}
        </div>
      </aside>

      <main className="main">
        {viewer && (
          <div className="viewer-pane">
            <div className="viewer-header">
              <span className="mono">{viewer.kind === 'diff' ? 'DIFF · ' : ''}{viewer.path}</span>
              <div style={{ display: 'flex', gap: 6 }}>
                <button className="secondary" style={{ padding: '2px 7px', fontSize: 11 }} onClick={() => mention(viewer.path)}>@ Mention</button>
                <button className="secondary" style={{ padding: '2px 7px', fontSize: 11 }} onClick={() => setViewer(null)}>Close</button>
              </div>
            </div>
            <div className="viewer-body">
              {viewer.kind === 'diff'
                ? renderDiffLines(viewer.content)
                : viewer.content.split('\n').map((line, i) => (
                    <div key={i} className="code-line">
                      <span className="line-no">{i + 1}</span>
                      <span>{line}</span>
                    </div>
                  ))}
            </div>
          </div>
        )}

        <div className="messages">
          {items.length === 0 && (
            <div className="msg" style={{ color: 'var(--muted)' }}>
              Workspace ready on <span className="mono">{status.project_root}</span>. Click any file on the left to inspect or hit <strong>@</strong> to mention it in chat.
            </div>
          )}
          {items.map((item) => {
            if (item.kind === 'diff') {
              return (
                <div key={item.id} className="diff-box">
                  <div className="diff-hdr" style={{ marginBottom: 4 }}>{item.title}</div>
                  {renderDiffLines(item.text)}
                </div>
              );
            }
            if (item.kind === 'tool') {
              return <ToolCard key={item.id} title={item.title || 'tool'} text={item.text} />;
            }
            return (
              <div key={item.id} className={`msg ${item.kind}`}>
                {item.title && <div style={{ fontWeight: 600, marginBottom: 4 }}>{item.title}</div>}
                {item.text}
              </div>
            );
          })}
          <div ref={endRef} />
        </div>

        {approval && (
          <div className="approval-card">
            <div style={{ fontSize: 12.5, whiteSpace: 'pre-wrap' }}>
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
          <input value={prompt} onChange={(e) => setPrompt(e.target.value)} placeholder={running ? 'Agent is running...' : 'Ask master-agent... (click @ on files/symbols to target exact code)'} disabled={running} />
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
            <span>Verified Free Models</span><span className="mono">{status.models.length}</span>
          </div>
          {status.index_stats && (
            <div className="kv"><span>Symbol Index</span><span className="mono">{status.index_stats.total_symbols} syms</span></div>
          )}
        </div>
        <div className="card">
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 6 }}>
            <h3 style={{ margin: 0 }}>Snapshots ({snapshots.length})</h3>
            <button className="secondary" style={{ padding: '3px 7px', fontSize: 10.5 }} onClick={() => rollback()} disabled={snapshots.length === 0}>Rollback</button>
          </div>
          {snapshots.length === 0 ? (
            <div style={{ fontSize: 12, color: 'var(--muted)' }}>No snapshots yet.</div>
          ) : (
            snapshots.slice(0, 6).map((s) => (
              <div key={s.id} className="snap-row">
                <span className="mono" title={s.target_path}>{s.id.slice(0, 8)} · {s.target_path.split('/').pop()}</span>
                <button className="secondary" style={{ padding: '2px 6px', fontSize: 10.5 }} onClick={() => rollback(s.id)}>Undo</button>
              </div>
            ))
          )}
        </div>
      </aside>
    </div>
  );
}
