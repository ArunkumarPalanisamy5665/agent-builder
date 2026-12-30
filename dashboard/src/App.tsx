import React, { useEffect, useMemo, useRef, useState } from 'react';

type Mode = 'plan' | 'ask' | 'auto';
type SidebarPanel = 'files' | 'search' | 'git' | 'snapshots' | 'models';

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
  start_line: number;
}

interface OpenTab {
  id: string;
  kind: 'file' | 'diff';
  path: string;
  label: string;
  content: string;
  savedContent?: string;
}

interface SavedSession {
  id: string;
  title: string;
  updatedAt: string;
  turns: ChatItem[];
}

const SLASH_COMMANDS = [
  { cmd: '/mode plan', desc: 'Switch to read-only Plan mode' },
  { cmd: '/mode ask', desc: 'Switch to Ask mode (confirm edits/commands)' },
  { cmd: '/mode auto', desc: 'Switch to Auto mode (still asks on dangerous cmds)' },
  { cmd: '/clear', desc: 'Start a fresh chat conversation' },
  { cmd: '/rollback', desc: 'Rollback the latest snapshot' },
  { cmd: '/snapshots', desc: 'Open Snapshots sidebar' },
  { cmd: '/help', desc: 'Show available slash commands' },
];

function AssistantMessage({ text }: { text: string }) {
  const parts = text.split(/(```[\s\S]*?```)/g);
  return (
    <div className="chat-assistant">
      {parts.map((part, i) => {
        if (part.startsWith('```') && part.endsWith('```')) {
          const inner = part.slice(3, -3);
          const nl = inner.indexOf('\n');
          const lang = nl >= 0 ? inner.slice(0, nl).trim() || 'code' : 'code';
          const code = nl >= 0 ? inner.slice(nl + 1) : inner;
          return (
            <div key={i} className="code-block">
              <div className="code-block-hdr">
                <span>{lang}</span>
                <button className="btn-sm" style={{ padding: '1px 6px', fontSize: 10 }} onClick={() => navigator.clipboard?.writeText(code)}>Copy</button>
              </div>
              <pre>{code}</pre>
            </div>
          );
        }
        return <span key={i}>{part}</span>;
      })}
      <div className="msg-copy-row">
        <button className="icon-btn" style={{ fontSize: 10.5 }} onClick={() => navigator.clipboard?.writeText(text)}>Copy reply</button>
      </div>
    </div>
  );
}

interface StatusPayload {
  project_root: string;
  mode: Mode;
  running: boolean;
  mock_mode: boolean;
  snapshots_count: number;
  index_stats?: { total_files: number; total_symbols: number } | null;
  providers: { id: string; enabled: boolean; configured: boolean }[];
  models: { provider_id: string; model_id: string; cooldown_until?: string | null }[];
}

function renderDiffLines(diff: string) {
  return diff.split('\n').map((line, i) => {
    let cls = 'code-row';
    if (line.startsWith('+++') || line.startsWith('---') || line.startsWith('@@')) cls += ' diff-hdr';
    else if (line.startsWith('+')) cls += ' diff-add';
    else if (line.startsWith('-')) cls += ' diff-del';
    return (
      <div key={i} className={cls}>
        <span className="code-ln">{i + 1}</span>
        <span>{line || ' '}</span>
      </div>
    );
  });
}

function highlightCodeLine(line: string, ext: string) {
  const trimmed = line.trimStart();
  if (trimmed.startsWith('//') || (ext === 'yaml' && trimmed.startsWith('#')) || (ext === 'py' && trimmed.startsWith('#'))) {
    return <span style={{ color: 'var(--syn-cmt)' }}>{line}</span>;
  }
  if (ext === 'yaml' || ext === 'yml') {
    const colonIdx = line.indexOf(':');
    if (colonIdx > 0 && !trimmed.startsWith('-')) {
      return (
        <>
          <span style={{ color: 'var(--syn-key)' }}>{line.slice(0, colonIdx)}</span>
          <span>:</span>
          <span style={{ color: 'var(--syn-str)' }}>{line.slice(colonIdx + 1)}</span>
        </>
      );
    }
  }
  const kw = /^(\s*)(class|struct|enum|impl|fn|pub|import|export|const|final|let|var|return|async|await|if|else|for|while|void|bool|String|int|double|true|false|null)\b(.*)$/;
  const m = line.match(kw);
  if (m) {
    return (
      <>
        <span>{m[1]}</span>
        <span style={{ color: 'var(--syn-key)' }}>{m[2]}</span>
        <span>{m[3]}</span>
      </>
    );
  }
  return <span>{line}</span>;
}

function ToolCard({ title, text }: { title: string; text: string }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="tool-card">
      <div className="tool-hdr" onClick={() => setOpen((o) => !o)}>
        <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
          {open ? '▾' : '▸'} {title}
        </span>
        <span style={{ flexShrink: 0, marginLeft: 8 }}>{open ? 'hide' : 'view'}</span>
      </div>
      {open && <div className="tool-body">{text}</div>}
    </div>
  );
}

export default function App() {
  const initialToken = useMemo(() => new URLSearchParams(window.location.search).get('token') || '', []);
  const [token, setToken] = useState(initialToken);
  const [tokenInput, setTokenInput] = useState(initialToken);
  const [authError, setAuthError] = useState('');
  const [status, setStatus] = useState<StatusPayload | null>(null);
  const [connected, setConnected] = useState(false);

  const [sidebarOpen, setSidebarOpen] = useState(true);
  const [chatOpen, setChatOpen] = useState(true);
  const [sidebarWidth, setSidebarWidth] = useState(235);
  const [chatWidth, setChatWidth] = useState(380);
  const [contextChips, setContextChips] = useState<string[]>([]);
  const [activePanel, setActivePanel] = useState<SidebarPanel>('files');
  const [saving, setSaving] = useState(false);
  const [tree, setTree] = useState<TreeNode[]>([]);
  const [expandedDirs, setExpandedDirs] = useState<Record<string, boolean>>({});
  const [projects, setProjects] = useState<ProjectOption[]>([]);
  const [searchQ, setSearchQ] = useState('');
  const [symbolHits, setSymbolHits] = useState<SymbolHit[]>([]);
  const [textHits, setTextHits] = useState('');
  const [gitBranch, setGitBranch] = useState('');
  const [gitFiles, setGitFiles] = useState<{ status: string; path: string }[]>([]);
  const [snapshots, setSnapshots] = useState<SnapshotItem[]>([]);

  // Center multi-tab editor
  const [tabs, setTabs] = useState<OpenTab[]>([]);
  const [activeTabId, setActiveTabId] = useState<string | null>(null);

  // Right Antigravity Agent pane
  const [items, setItems] = useState<ChatItem[]>([]);
  const [prompt, setPrompt] = useState('');
  const [approval, setApproval] = useState<ApprovalReq | null>(null);
  const [usage, setUsage] = useState<UsageStats | null>(null);
  const [subtasks, setSubtasks] = useState<SubTaskItem[]>([]);
  const [running, setRunning] = useState(false);
  const [mode, setMode] = useState<Mode>('ask');
  const [selectedModel, setSelectedModel] = useState('');
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [sessions, setSessions] = useState<SavedSession[]>([]);
  const [sessionId, setSessionId] = useState<string>(() => crypto.randomUUID().slice(0, 10));
  const [sessionSearch, setSessionSearch] = useState('');
  const endRef = useRef<HTMLDivElement>(null);

  const authHeaders = useMemo(
    () => ({ Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' }),
    [token]
  );

  const openFile = async (path: string, tok = token) => {
    const res = await fetch(`/api/file?path=${encodeURIComponent(path)}`, {
      headers: { Authorization: `Bearer ${tok}` },
    });
    if (!res.ok) return;
    const data = await res.json();
    const id = `file:${data.path}`;
    const label = data.path.split('/').pop() || data.path;
    setTabs((prev) =>
      prev.some((t) => t.id === id)
        ? prev
        : [...prev, { id, kind: 'file', path: data.path, label, content: data.content, savedContent: data.content }]
    );
    setActiveTabId(id);
  };

  const saveActiveFile = async () => {
    const tab = tabs.find((t) => t.id === activeTabId && t.kind === 'file');
    if (!tab || saving) return;
    setSaving(true);
    try {
      const res = await fetch('/api/file', {
        method: 'POST',
        headers: authHeaders,
        body: JSON.stringify({ path: tab.path, content: tab.content }),
      });
      if (res.ok) {
        setTabs((prev) => prev.map((t) => (t.id === tab.id ? { ...t, savedContent: tab.content } : t)));
        refreshStatus(token, false);
      }
    } finally {
      setSaving(false);
    }
  };

  const createEntry = async (kind: 'file' | 'dir') => {
    const label = kind === 'dir' ? 'New folder path (relative):' : 'New file path (relative):';
    const path = window.prompt(label)?.trim();
    if (!path) return;
    const res = await fetch('/api/fs/create', {
      method: 'POST',
      headers: authHeaders,
      body: JSON.stringify({ path, kind }),
    });
    if (!res.ok) {
      const err = await res.json().catch(() => ({ error: 'Create failed' }));
      setItems((p) => [...p, { id: crypto.randomUUID(), kind: 'error', text: err.error || 'Create failed' }]);
      return;
    }
    await loadWorkspace(token, false);
    if (kind === 'file') openFile(path);
  };

  const flatFiles = useMemo(() => {
    const out: string[] = [];
    const walk = (nodes: TreeNode[]) => {
      for (const n of nodes) {
        if (n.kind === 'file') out.push(n.path);
        else if (n.children) walk(n.children);
      }
    };
    walk(tree);
    return out;
  }, [tree]);

  const atMatch = useMemo(() => {
    const m = prompt.match(/(?:^|\s)@([^\s]*)$/);
    return m ? m[1].toLowerCase() : null;
  }, [prompt]);

  const atSuggestions = useMemo(() => {
    if (atMatch === null) return [];
    return flatFiles.filter((f) => f.toLowerCase().includes(atMatch)).slice(0, 8);
  }, [atMatch, flatFiles]);

  const openDiffTab = (path: string, diff: string) => {
    const id = `diff:${path}`;
    const label = `Δ ${path.split('/').pop() || path}`;
    setTabs((prev) => {
      const exists = prev.find((t) => t.id === id);
      if (exists) return prev.map((t) => (t.id === id ? { ...t, content: diff } : t));
      return [...prev, { id, kind: 'diff', path, label, content: diff }];
    });
    setActiveTabId(id);
  };

  const openGitDiff = async (path: string) => {
    const res = await fetch(`/api/git/diff?path=${encodeURIComponent(path)}`, {
      headers: { Authorization: `Bearer ${token}` },
    });
    if (res.ok) {
      const data = await res.json();
      openDiffTab(path || 'working-tree', data.diff || '(no diff)');
    }
  };

  const closeTab = (id: string, e: React.MouseEvent) => {
    e.stopPropagation();
    setTabs((prev) => {
      const next = prev.filter((t) => t.id !== id);
      if (activeTabId === id) setActiveTabId(next.length ? next[next.length - 1].id : null);
      return next;
    });
  };

  const loadWorkspace = async (tok = token, autoOpenFirst = false) => {
    const hdr = { Authorization: `Bearer ${tok}` };
    const [tRes, gRes] = await Promise.all([
      fetch('/api/tree', { headers: hdr }),
      fetch('/api/git/status', { headers: hdr }),
    ]);
    if (tRes.ok) {
      const nodes: TreeNode[] = (await tRes.json()).tree || [];
      setTree(nodes);
      if (autoOpenFirst) {
        const preferred = nodes.find((n) => n.kind === 'file' && ['pubspec.yaml', 'Cargo.toml', 'package.json', 'README.md'].includes(n.name))
          || nodes.find((n) => n.kind === 'file');
        if (preferred) openFile(preferred.path, tok);
      }
    }
    if (gRes.ok) {
      const g = await gRes.json();
      setGitBranch(g.branch || '');
      setGitFiles(g.files || []);
    }
  };

  const refreshStatus = async (tok = token, autoOpen = false) => {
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

      const [sRes, hRes, pRes, sessRes] = await Promise.all([
        fetch('/api/snapshots', { headers: { Authorization: `Bearer ${tok}` } }),
        fetch('/api/history', { headers: { Authorization: `Bearer ${tok}` } }),
        fetch('/api/projects', { headers: { Authorization: `Bearer ${tok}` } }),
        fetch('/api/sessions', { headers: { Authorization: `Bearer ${tok}` } }),
      ]);
      if (sRes.ok) setSnapshots((await sRes.json()).snapshots || []);
      if (hRes.ok) {
        const hd = await hRes.json();
        if (Array.isArray(hd.history) && hd.history.length > 0) {
          setItems((prev) => (prev.length === 0 ? hd.history : prev));
        }
      }
      if (pRes.ok) setProjects((await pRes.json()).projects || []);
      if (sessRes.ok) setSessions((await sessRes.json()).sessions || []);
      await loadWorkspace(tok, autoOpen);
    } catch {
      setAuthError('Cannot reach master-agent backend on 127.0.0.1.');
    }
  };

  useEffect(() => {
    if (!token) return;
    refreshStatus(token, true);
    const proto = window.location.protocol === 'https:' ? 'wss' : 'ws';
    const ws = new WebSocket(`${proto}://${window.location.host}/ws?token=${encodeURIComponent(token)}`);
    ws.onopen = () => setConnected(true);
    ws.onclose = () => setConnected(false);
    ws.onmessage = (evt) => {
      const msg = JSON.parse(evt.data);
      switch (msg.type) {
        case 'status':
          setRunning(Boolean(msg.running));
          if (msg.mode === 'plan' || msg.mode === 'ask' || msg.mode === 'auto') setMode(msg.mode);
          if (msg.message) setItems((p) => [...p, { id: crypto.randomUUID(), kind: 'tool', title: 'status', text: msg.message }]);
          break;
        case 'token_delta':
          setItems((p) => {
            const last = p[p.length - 1];
            if (last && last.kind === 'assistant') return [...p.slice(0, -1), { ...last, text: last.text + msg.text }];
            return [...p, { id: crypto.randomUUID(), kind: 'assistant', text: msg.text }];
          });
          break;
        case 'tool_start':
          setItems((p) => [...p, { id: crypto.randomUUID(), kind: 'tool', title: `${msg.name} ${msg.summary}`, text: 'Running...' }]);
          break;
        case 'tool_end':
          setItems((p) => [...p, { id: crypto.randomUUID(), kind: 'tool', title: `done: ${msg.name}`, text: msg.output }]);
          refreshStatus(token, false);
          break;
        case 'diff':
          openDiffTab(msg.path, msg.diff);
          break;
        case 'approval_required':
          setApproval({ id: msg.id, reason: msg.reason, category: msg.category, diff: msg.diff });
          break;
        case 'sub_task_update':
          setSubtasks((p) => {
            const next: SubTaskItem = { id: msg.id, title: msg.title, status: msg.status, detail: msg.detail || '' };
            const i = p.findIndex((x) => x.id === msg.id);
            if (i === -1) return [...p, next];
            const c = [...p];
            c[i] = next;
            return c;
          });
          break;
        case 'usage':
          setUsage(msg);
          break;
        case 'error':
          setItems((p) => [...p, { id: crypto.randomUUID(), kind: 'error', text: msg.message }]);
          break;
      }
    };
    return () => ws.close();
  }, [token]);

  useEffect(() => {
    endRef.current?.scrollIntoView({ behavior: 'smooth' });
  }, [items, approval]);

  // Auto-save active session when user/assistant messages exist.
  useEffect(() => {
    if (!token || items.length === 0 || running) return;
    const firstUser = items.find((i) => i.kind === 'user');
    if (!firstUser) return;
    const title = firstUser.text.slice(0, 60);
    const timer = setTimeout(async () => {
      const res = await fetch('/api/sessions', {
        method: 'POST',
        headers: authHeaders,
        body: JSON.stringify({ id: sessionId, title, turns: items.slice(-60) }),
      });
      if (res.ok) {
        const data = await res.json();
        if (Array.isArray(data.sessions)) setSessions(data.sessions);
      }
    }, 500);
    return () => clearTimeout(timer);
  }, [items, running, sessionId, token]);

  const startNewSession = async () => {
    await fetch('/api/clear', { method: 'POST', headers: authHeaders });
    setSessionId(crypto.randomUUID().slice(0, 10));
    setItems([]);
    setSubtasks([]);
    setDrawerOpen(false);
  };

  const loadSession = (s: SavedSession) => {
    setSessionId(s.id);
    setItems(s.turns || []);
    setDrawerOpen(false);
  };

  const deleteSession = async (id: string, e: React.MouseEvent) => {
    e.stopPropagation();
    const res = await fetch(`/api/sessions?id=${encodeURIComponent(id)}`, {
      method: 'DELETE',
      headers: { Authorization: `Bearer ${token}` },
    });
    if (res.ok) {
      setSessions((await res.json()).sessions || []);
    }
  };

  const slashSuggestions = useMemo(() => {
    if (!prompt.startsWith('/')) return [];
    const q = prompt.toLowerCase();
    return SLASH_COMMANDS.filter((c) => c.cmd.toLowerCase().startsWith(q));
  }, [prompt]);

  const activeTab = tabs.find((t) => t.id === activeTabId) || null;
  const isDirty = activeTab?.kind === 'file' && activeTab.savedContent !== undefined && activeTab.content !== activeTab.savedContent;

  const mention = (ref: string) => {
    setContextChips((prev) => (prev.includes(ref) ? prev : [...prev, ref]));
  };

  const startResize = (side: 'left' | 'right', e: React.MouseEvent) => {
    e.preventDefault();
    const startX = e.clientX;
    const startW = side === 'left' ? sidebarWidth : chatWidth;
    const onMove = (ev: MouseEvent) => {
      const dx = ev.clientX - startX;
      if (side === 'left') setSidebarWidth(Math.max(170, Math.min(420, startW + dx)));
      else setChatWidth(Math.max(280, Math.min(620, startW - dx)));
    };
    const onUp = () => {
      window.removeEventListener('mousemove', onMove);
      window.removeEventListener('mouseup', onUp);
    };
    window.addEventListener('mousemove', onMove);
    window.addEventListener('mouseup', onUp);
  };

  const sendChat = async (e?: React.FormEvent, overrideText?: string) => {
    e?.preventDefault();
    const raw = (overrideText ?? prompt).trim();
    if (!raw || running) return;

    // Handle local slash commands right inside the composer.
    if (raw.startsWith('/')) {
      setPrompt('');
      if (raw === '/mode plan') {
        await switchMode('plan');
        setItems((p) => [...p, { id: crypto.randomUUID(), kind: 'tool', title: 'mode', text: 'Switched to PLAN mode (read-only).' }]);
        return;
      }
      if (raw === '/mode ask') {
        await switchMode('ask');
        setItems((p) => [...p, { id: crypto.randomUUID(), kind: 'tool', title: 'mode', text: 'Switched to ASK mode.' }]);
        return;
      }
      if (raw === '/mode auto') {
        await switchMode('auto');
        setItems((p) => [...p, { id: crypto.randomUUID(), kind: 'tool', title: 'mode', text: 'Switched to AUTO mode (still asks on delete, push, install, network, outside-root).' }]);
        return;
      }
      if (raw === '/clear') {
        await startNewSession();
        return;
      }
      if (raw === '/rollback') {
        await rollback();
        return;
      }
      if (raw === '/snapshots') {
        setActivePanel('snapshots');
        setSidebarOpen(true);
        return;
      }
      if (raw === '/help') {
        const list = SLASH_COMMANDS.map((c) => `${c.cmd} — ${c.desc}`).join('\n');
        setItems((p) => [...p, { id: crypto.randomUUID(), kind: 'assistant', text: `Available commands:\n\n\`\`\`text\n${list}\n\`\`\`` }]);
        return;
      }
    }

    const chipPrefix = contextChips.length ? `${contextChips.map((c) => `@${c}`).join(' ')} ` : '';
    const p = `${chipPrefix}${raw}`.trim();
    setItems((prev) => [...prev, { id: crypto.randomUUID(), kind: 'user', text: p }]);
    if (!overrideText) setPrompt('');
    setContextChips([]);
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

  const switchMode = async (m: Mode) => {
    setMode(m);
    await fetch('/api/mode', { method: 'POST', headers: authHeaders, body: JSON.stringify({ mode: m }) });
  };

  const selectProject = async (path: string) => {
    if (!path || running) return;
    const res = await fetch('/api/project', { method: 'POST', headers: authHeaders, body: JSON.stringify({ path }) });
    if (!res.ok) return;
    setTabs([]);
    setActiveTabId(null);
    setItems([]);
    setSubtasks([]);
    setApproval(null);
    setExpandedDirs({});
    await refreshStatus(token, true);
  };

  const decideApproval = async (approved: boolean) => {
    if (!approval) return;
    await fetch('/api/approve', { method: 'POST', headers: authHeaders, body: JSON.stringify({ id: approval.id, approved }) });
    setApproval(null);
  };

  const rollback = async (id?: string) => {
    const res = await fetch('/api/rollback', { method: 'POST', headers: authHeaders, body: JSON.stringify({ id }) });
    if (res.ok) refreshStatus(token, false);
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

  const togglePanel = (panel: SidebarPanel) => {
    if (activePanel === panel && sidebarOpen) setSidebarOpen(false);
    else {
      setActivePanel(panel);
      setSidebarOpen(true);
    }
  };

  const renderTree = (nodes: TreeNode[], depth = 0) =>
    nodes.map((n) => {
      const isOpen = Boolean(expandedDirs[n.path]);
      const isSelected = activeTab?.path === n.path && activeTab.kind === 'file';
      return (
        <div key={n.path}>
          <div
            className={`tree-row ${n.kind === 'dir' ? 'dir' : ''} ${isSelected ? 'selected' : ''}`}
            style={{ paddingLeft: 8 + depth * 12 }}
            onClick={() => {
              if (n.kind === 'dir') setExpandedDirs((p) => ({ ...p, [n.path]: !p[n.path] }));
              else openFile(n.path);
            }}
          >
            <span className="tree-label">
              {n.kind === 'dir' ? (isOpen ? '▾ ' : '▸ ') : '  '}
              {n.name}
            </span>
            {n.kind === 'file' && (
              <button className="at-btn" onClick={(e) => { e.stopPropagation(); mention(n.path); }}>@</button>
            )}
          </div>
          {n.kind === 'dir' && isOpen && n.children && renderTree(n.children, depth + 1)}
        </div>
      );
    });

  if (!token || !status) {
    return (
      <div className="token-gate">
        <div className="gate-card">
          <div style={{ fontSize: 14, fontWeight: 600, marginBottom: 8, color: 'var(--text-bright)' }}>master-agent — Localhost Auth</div>
          <div style={{ fontSize: 12.5, color: 'var(--muted)', marginBottom: 12 }}>
            Paste the session token printed by <code>master-agent serve</code> (or open the URL with <code>?token=...</code>).
          </div>
          {authError && <div className="chat-error" style={{ marginBottom: 10 }}>{authError}</div>}
          <div style={{ display: 'flex', gap: 8 }}>
            <input className="input-sm" value={tokenInput} onChange={(e) => setTokenInput(e.target.value)} placeholder="Paste session token..." />
            <button className="btn-sm btn-primary" onClick={() => setToken(tokenInput.trim())}>Connect</button>
          </div>
        </div>
      </div>
    );
  }

  const activeFileSnap = activeTab
    ? snapshots.find((s) => s.target_path.endsWith(activeTab.path))
    : undefined;

  return (
    <div className="ide-shell">
      {/* Top IDE Titlebar (from agent-builder style) */}
      <header className="titlebar">
        <div className="title-left">
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none">
            <rect width="24" height="24" rx="6" fill="#3b82f6" />
            <path d="M7 16L12 6L17 16H14.2L12 11.4L9.8 16H7Z" fill="#fff" />
          </svg>
          <span>master-agent</span>
        </div>
        <div className="title-center">
          {status.project_root.split('/').pop()}
          {activeTab ? ` — ${activeTab.label}` : ''}
        </div>
        <div className="title-actions">
          <button className="tb-btn" title="Workspaces Welcome" onClick={() => setActiveTabId(null)}>⌂</button>
          <button className={`tb-btn ${sidebarOpen ? 'active' : ''}`} title="Toggle Sidebar" onClick={() => setSidebarOpen((v) => !v)}>◧</button>
          <button className={`tb-btn ${chatOpen ? 'active' : ''}`} title="Toggle Agent Chat" onClick={() => setChatOpen((v) => !v)}>◨</button>
        </div>
      </header>

      <div className="workbench">
        {/* 1. Far-left Activity Bar (crisp SVG icons) */}
        <nav className="activity-bar">
          <button className={`act-btn ${activePanel === 'files' && sidebarOpen ? 'active' : ''}`} title="Explorer" onClick={() => togglePanel('files')}>
            <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7"><path d="M3 7v11a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2V9a2 2 0 0 0-2-2h-7l-2-2H5a2 2 0 0 0-2 2z" /></svg>
          </button>
          <button className={`act-btn ${activePanel === 'search' && sidebarOpen ? 'active' : ''}`} title="Search" onClick={() => togglePanel('search')}>
            <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7"><circle cx="11" cy="11" r="7" /><path d="M20 20l-4-4" /></svg>
          </button>
          <button className={`act-btn ${activePanel === 'git' && sidebarOpen ? 'active' : ''}`} title="Source Control" onClick={() => togglePanel('git')}>
            <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7"><circle cx="6" cy="6" r="2.5" /><circle cx="18" cy="6" r="2.5" /><circle cx="6" cy="18" r="2.5" /><path d="M6 8.5v7M18 8.5c0 4-12 3-12 7" /></svg>
            {gitFiles.length > 0 && <span className="act-badge">{gitFiles.length}</span>}
          </button>
          <button className={`act-btn ${activePanel === 'snapshots' && sidebarOpen ? 'active' : ''}`} title="Snapshots" onClick={() => togglePanel('snapshots')}>
            <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7"><path d="M3 12a9 9 0 1 0 3-6.7L3 8" /><path d="M3 3v5h5" /></svg>
            {snapshots.length > 0 && <span className="act-badge">{snapshots.length}</span>}
          </button>
          <button className={`act-btn ${activePanel === 'models' && sidebarOpen ? 'active' : ''}`} title="Providers & Quota" onClick={() => togglePanel('models')}>
            <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7"><path d="M13 2L3 14h8l-1 8 10-12h-8l1-8z" /></svg>
          </button>
        </nav>

        {/* 2. Collapsible Resizable Sidebar */}
        {sidebarOpen && (
          <>
            <aside className="sidebar-left" style={{ width: sidebarWidth }}>
        <div className="sidebar-hdr">
          <span>{activePanel}</span>
          <div style={{ display: 'flex', gap: 2 }}>
            {activePanel === 'files' && (
              <>
                <button className="tb-btn" title="New File" onClick={() => createEntry('file')}>+📄</button>
                <button className="tb-btn" title="New Folder" onClick={() => createEntry('dir')}>+📁</button>
              </>
            )}
            <button className="tb-btn" title="Refresh" onClick={() => loadWorkspace(token, false)}>↻</button>
          </div>
        </div>
        <div style={{ padding: '6px 8px', borderBottom: '1px solid var(--border)' }}>
          <select className="project-select" value={status.project_root} onChange={(e) => selectProject(e.target.value)} disabled={running} title={status.project_root}>
            {!projects.some((p) => p.path === status.project_root) && (
              <option value={status.project_root}>{status.project_root.split('/').pop()}</option>
            )}
            {projects.map((p) => (
              <option key={p.path} value={p.path}>{p.name}</option>
            ))}
          </select>
        </div>
        <div className="sidebar-scroll">
          {activePanel === 'files' && renderTree(tree)}
          {activePanel === 'search' && (
            <div style={{ padding: '0 4px', display: 'flex', flexDirection: 'column', gap: 8 }}>
              <form onSubmit={runSearch} style={{ display: 'flex', gap: 4 }}>
                <input className="input-sm" value={searchQ} onChange={(e) => setSearchQ(e.target.value)} placeholder="Symbol or text..." />
                <button className="btn-sm btn-primary" type="submit">Go</button>
              </form>
              {symbolHits.map((s, i) => (
                <div key={`${s.file_path}:${i}`} className="tree-row" onClick={() => openFile(s.file_path)}>
                  <span className="tree-label mono">{s.name} :{s.start_line}</span>
                  <button className="at-btn" onClick={(e) => { e.stopPropagation(); mention(`${s.file_path}:${s.start_line}`); }}>@</button>
                </div>
              ))}
              {textHits && <pre className="tool-body" style={{ borderRadius: 5 }}>{textHits}</pre>}
            </div>
          )}
          {activePanel === 'git' && (
            <div style={{ padding: '0 6px', display: 'flex', flexDirection: 'column', gap: 6 }}>
              <div style={{ fontSize: 11.5, color: 'var(--muted)' }}>Branch: <span className="mono">{gitBranch || '-'}</span></div>
              <button className="btn-sm" onClick={() => openGitDiff('')}>View Full Diff</button>
              {gitFiles.length === 0 ? (
                <div style={{ color: 'var(--muted)', fontSize: 12 }}>Clean working tree.</div>
              ) : (
                gitFiles.map((f) => (
                  <div key={f.path} className="tree-row" onClick={() => openGitDiff(f.path)}>
                    <span className="tree-label mono">{f.status} {f.path}</span>
                  </div>
                ))
              )}
            </div>
          )}
          {activePanel === 'snapshots' && (
            <div style={{ padding: '0 6px', display: 'flex', flexDirection: 'column', gap: 6 }}>
              <button className="btn-sm" onClick={() => rollback()} disabled={snapshots.length === 0}>Rollback Latest</button>
              {snapshots.map((s) => (
                <div key={s.id} className="tree-row">
                  <span className="tree-label mono" title={s.target_path}>{s.id.slice(0, 6)} · {s.target_path.split('/').pop()}</span>
                  <button className="btn-sm" style={{ padding: '1px 6px' }} onClick={() => rollback(s.id)}>Undo</button>
                </div>
              ))}
            </div>
          )}
          {activePanel === 'models' && (
            <div style={{ padding: '0 6px', display: 'flex', flexDirection: 'column', gap: 6, fontSize: 12 }}>
              {status.providers.map((p) => (
                <div key={p.id} style={{ display: 'flex', justifyContent: 'space-between' }}>
                  <span>{p.id}</span>
                  <span className="mono" style={{ color: p.configured ? 'var(--green)' : 'var(--muted)' }}>
                    {!p.enabled ? 'off' : p.configured ? 'ready' : 'no key'}
                  </span>
                </div>
              ))}
              <div style={{ borderTop: '1px solid var(--border)', paddingTop: 6, color: 'var(--muted)' }}>
                Verified free models: <strong style={{ color: 'var(--text)' }}>{status.models.length}</strong>
              </div>
              {usage && (
                <div style={{ borderTop: '1px solid var(--border)', paddingTop: 6, fontSize: 11.5 }}>
                  <div>Last turn: <span className="mono">{usage.total_tokens} ({usage.estimated ? 'est' : 'api'})</span></div>
                  <div>In/Out: <span className="mono">{usage.prompt_tokens}/{usage.completion_tokens}</span></div>
                  <div>Steps/Time: <span className="mono">{usage.steps} · {usage.elapsed_secs.toFixed(2)}s</span></div>
                </div>
              )}
            </div>
          )}
        </div>
      </aside>
            <div className="resizer" onMouseDown={(e) => startResize('left', e)} />
          </>
        )}

      {/* 3. Center Code Editor with Multi-File Tabs + Breadcrumb + Welcome Workspaces */}
      <main className="editor-pane">
        <div className="tab-bar">
          {tabs.map((t) => {
            const tabDirty = t.kind === 'file' && t.savedContent !== undefined && t.content !== t.savedContent;
            return (
              <div key={t.id} className={`editor-tab ${t.id === activeTabId ? 'active' : ''}`} onClick={() => setActiveTabId(t.id)}>
                <span>{tabDirty ? '• ' : ''}{t.label}</span>
                <button className="tab-close" onClick={(e) => closeTab(t.id, e)}>×</button>
              </div>
            );
          })}
        </div>
        {activeTab ? (
          <>
            <div className="breadcrumb">
              <span>{activeTab.path.replaceAll('/', ' › ')}</span>
              <div style={{ display: 'flex', gap: 6 }}>
                {isDirty && (
                  <button className="btn-sm btn-primary" style={{ padding: '1px 7px', fontSize: 10.5 }} onClick={saveActiveFile} disabled={saving}>
                    {saving ? 'Saving...' : 'Save (⌘S)'}
                  </button>
                )}
                {activeFileSnap && (
                  <button className="btn-sm" style={{ padding: '1px 6px', fontSize: 10.5 }} onClick={() => rollback(activeFileSnap.id)}>↶ Rollback</button>
                )}
                <button className="btn-sm" style={{ padding: '1px 6px', fontSize: 10.5 }} onClick={() => mention(activeTab.path)}>@ Add to Chat</button>
              </div>
            </div>
            {activeTab.kind === 'diff' ? (
              <div className="code-scroll">{renderDiffLines(activeTab.content)}</div>
            ) : (
              <div className="editable-wrap">
                <div className="editable-lines">
                  {activeTab.content.split('\n').map((_, i) => (
                    <div key={i}>{i + 1}</div>
                  ))}
                </div>
                <textarea
                  className="editable-area"
                  spellCheck={false}
                  value={activeTab.content}
                  onChange={(e) => {
                    const val = e.target.value;
                    setTabs((prev) => prev.map((t) => (t.id === activeTab.id ? { ...t, content: val } : t)));
                  }}
                  onKeyDown={(e) => {
                    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 's') {
                      e.preventDefault();
                      saveActiveFile();
                    }
                  }}
                />
              </div>
            )}
          </>
        ) : (
          <div className="empty-editor">
            <div style={{ fontSize: 17, fontWeight: 600, color: 'var(--text-bright)' }}>master-agent IDE</div>
            <div style={{ fontSize: 12.5 }}>Open a workspace or click any file in the Explorer.</div>
            <div className="welcome-card-list">
              {projects.slice(0, 8).map((p) => (
                <div key={p.path} className="ws-item" onClick={() => selectProject(p.path)}>
                  <span>📁 {p.name}</span>
                  <span className="mono" style={{ fontSize: 10.5, color: 'var(--muted)' }}>
                    {p.path === status.project_root ? 'active' : 'open'}
                  </span>
                </div>
              ))}
            </div>
          </div>
        )}
      </main>

      {/* 4. Right Antigravity-style Agent Chat Pane */}
      {chatOpen && (
        <>
          <div className="resizer" onMouseDown={(e) => startResize('right', e)} />
          <section className="agent-pane" style={{ width: chatWidth }}>
        {drawerOpen && (
          <div className="conv-drawer">
            <div className="conv-head">
              <span>Conversations ({sessions.length})</span>
              <button className="icon-btn" onClick={() => setDrawerOpen(false)}>✕</button>
            </div>
            <button className="btn-sm btn-primary" onClick={startNewSession}>＋ New Conversation</button>
            <input
              className="input-sm"
              placeholder="Search conversations..."
              value={sessionSearch}
              onChange={(e) => setSessionSearch(e.target.value)}
            />
            <div className="conv-list">
              {sessions
                .filter((s) => s.title.toLowerCase().includes(sessionSearch.toLowerCase()))
                .map((s) => (
                  <div
                    key={s.id}
                    className={`conv-item ${s.id === sessionId ? 'active' : ''}`}
                    onClick={() => loadSession(s)}
                  >
                    <span className="tree-label">{s.title}</span>
                    <button className="tab-close" onClick={(e) => deleteSession(s.id, e)}>×</button>
                  </div>
                ))}
              {sessions.length === 0 && (
                <div style={{ fontSize: 12, color: 'var(--muted)', padding: 6 }}>No saved chats yet.</div>
              )}
            </div>
          </div>
        )}
        <div className="agent-hdr">
          <div style={{ display: 'flex', alignItems: 'center', gap: 6, minWidth: 0 }}>
            <button className="icon-btn" title="Conversations" onClick={() => setDrawerOpen(true)}>☰</button>
            <span className="agent-title">{status.project_root.split('/').pop()} — Agent</span>
          </div>
          <div className="agent-actions">
            <button className="icon-btn" title="New Conversation" onClick={startNewSession} disabled={running}>＋</button>
            <button className="icon-btn" title="Models & Usage" onClick={() => togglePanel('models')}>⋯</button>
          </div>
        </div>

        <div className="chat-scroll">
          {items.length === 0 && (
            <div className="greeting-box">
              <h2>What are we building today?</h2>
              <div style={{ fontSize: 12 }}>
                {status.mock_mode ? 'Mock mode active (0 API quota).' : 'Strict free-tier routing active.'}
              </div>
              <div className="quick-chips">
                <button className="plan-pill" onClick={() => sendChat(undefined, 'edit demo note')}>Edit demo note</button>
                <button className="plan-pill" onClick={() => sendChat(undefined, 'delete demo note')}>Delete guard</button>
                <button className="plan-pill" onClick={() => setPrompt('add auth and billing')}>Try split plan</button>
              </div>
            </div>
          )}
          {items.map((item) => {
            if (item.kind === 'user') return <div key={item.id} className="chat-user">{item.text}</div>;
            if (item.kind === 'error') return <div key={item.id} className="chat-error">{item.text}</div>;
            if (item.kind === 'tool') return <ToolCard key={item.id} title={item.title || 'tool'} text={item.text} />;
            return <AssistantMessage key={item.id} text={item.text} />;
          })}
          <div ref={endRef} />
        </div>

        {subtasks.length > 0 && (
          <div className="subtasks-strip">
            <div style={{ fontSize: 10.5, color: 'var(--muted)', textTransform: 'uppercase' }}>Subtasks</div>
            {subtasks.map((s) => (
              <div key={s.id} style={{ display: 'flex', justifyContent: 'space-between', fontSize: 11.5 }}>
                <span className="mono">{s.id} · {s.title}</span>
                <span className={`badge ${s.status === 'passed' ? 'ok' : s.status === 'failed' || s.status === 'conflict' ? 'err' : s.status === 'running' ? 'run' : ''}`}>{s.status}</span>
              </div>
            ))}
          </div>
        )}

        {approval && (
          <div className="approval-box">
            <div style={{ whiteSpace: 'pre-wrap' }}><strong>Approval ({approval.category}):</strong>{'\n'}{approval.reason}</div>
            <div style={{ display: 'flex', gap: 6 }}>
              <button className="btn-sm btn-primary" onClick={() => decideApproval(true)}>Approve</button>
              <button className="btn-sm btn-danger" onClick={() => decideApproval(false)}>Deny</button>
            </div>
          </div>
        )}

        <form className="composer-wrap" onSubmit={sendChat}>
          {slashSuggestions.length > 0 && atSuggestions.length === 0 && (
            <div className="slash-hint">
              {slashSuggestions.map((sc) => (
                <div key={sc.cmd} className="pop-item" onClick={() => setPrompt(sc.cmd)}>
                  <strong>{sc.cmd}</strong> <span style={{ color: 'var(--muted)' }}>— {sc.desc}</span>
                </div>
              ))}
            </div>
          )}
          {atSuggestions.length > 0 && (
            <div className="file-popover">
              {atSuggestions.map((f) => (
                <div
                  key={f}
                  className="pop-item"
                  onClick={() => {
                    mention(f);
                    setPrompt((p) => p.replace(/(?:^|\s)@[^\s]*$/, '').trim());
                  }}
                >
                  @{f}
                </div>
              ))}
            </div>
          )}
          {contextChips.length > 0 && (
            <div className="context-chips">
              {contextChips.map((c) => (
                <span key={c} className="chip">
                  @{c.split('/').pop()}
                  <button type="button" onClick={() => setContextChips((p) => p.filter((x) => x !== c))}>×</button>
                </span>
              ))}
            </div>
          )}
          <textarea
            className="composer-input"
            rows={2}
            value={prompt}
            onChange={(e) => setPrompt(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && !e.shiftKey) {
                e.preventDefault();
                sendChat();
              }
            }}
            placeholder={running ? 'Agent is running...' : 'Ask anything, @ to mention files...'}
            disabled={running}
          />
          <div className="composer-footer">
            <div className="composer-pills">
              <select className="pill-select" value={selectedModel} onChange={(e) => setSelectedModel(e.target.value)}>
                <option value="">Auto Free</option>
                {status.models.map((m) => (
                  <option key={`${m.provider_id}:${m.model_id}`} value={m.model_id}>
                    {m.model_id}
                  </option>
                ))}
              </select>
              <select className="pill-select" value={mode} onChange={(e) => switchMode(e.target.value as Mode)}>
                <option value="plan">Plan</option>
                <option value="ask">Ask</option>
                <option value="auto">Auto</option>
              </select>
              <button type="button" className="plan-pill" disabled={!prompt.trim() || running} onClick={runPlan}>Split Plan</button>
            </div>
            {running ? (
              <button type="button" className="send-circle stop" title="Stop" onClick={stopTurn}>■</button>
            ) : (
              <button type="submit" className="send-circle" title="Send" disabled={!prompt.trim()}>→</button>
            )}
          </div>
        </form>
          </section>
        </>
      )}
      </div>

      {/* 5. Bottom Status Bar */}
      <footer className="status-bar">
        <div className="status-group">
          <span>⎇ {gitBranch || 'no-git'}</span>
          <span className={connected ? 'dot-ok' : 'dot-err'}>● {connected ? 'WS LIVE' : 'OFFLINE'}</span>
          {status.mock_mode && <span className="dot-warn">MOCK · 0 QUOTA</span>}
        </div>
        <div className="status-group">
          <span>{usage ? `${usage.total_tokens} tok (${usage.estimated ? 'est' : 'api'})` : '0 tok'}</span>
          <span>{status.index_stats?.total_symbols ?? 0} syms</span>
          <span>{mode.toUpperCase()}</span>
          <span>master-agent</span>
        </div>
      </footer>
    </div>
  );
}
