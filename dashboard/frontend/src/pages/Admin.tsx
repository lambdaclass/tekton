import { useState } from 'react';
import { useQuery, useMutation, useQueryClient } from '@tanstack/react-query';
import {
  listUsers,
  setUserRole,
  getUserRepos,
  setUserRepos,
  listSecrets,
  createSecret,
  deleteSecret,
  listPolicies,
  createPolicy,
  deletePolicy,
  listOrgPolicies,
  createOrgPolicy,
  deleteOrgPolicy,
  listPresets,
  getMe,
  listIntakeSources,
  createIntakeSource,
  updateIntakeSource,
  deleteIntakeSource,
  toggleIntakeSource,
  listIntakeIssues,
  listIntakeLogs,
  testPollSource,
  listSentrySources,
  createSentrySource,
  updateSentrySource,
  deleteSentrySource,
  toggleSentrySource,
  listSentryIssues,
  testSentrySource,
  getPreviewSettings,
  setPreviewSettings,
  listAgentSources,
  listCronJobs,
  createCronJob,
  updateCronJob,
  deleteCronJob,
  toggleCronJob,
  runCronJob,
  listCronJobRuns,
  createAgentSource,
  updateAgentSource,
  deleteAgentSource,
  HARNESSES,
} from '@/lib/api';
import type {
  CronJob,
  CronJobInput,
  PolicyPreset,
  IntakeSource,
  SentrySource,
  SentrySourceInput,
  AgentSource,
  AgentSourceInput,
  AgentRuntime,
} from '@/lib/api';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Badge } from '@/components/ui/badge';
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogDescription,
  DialogFooter,
} from '@/components/ui/dialog';
import { Textarea } from '@/components/ui/textarea';
import { Users, KeyRound, Shield, Building, Trash2, Plus, X, Settings, Zap, Eye, ScrollText, FlaskConical, Pencil, Info, Bug, Moon, Bot, Clock, Play, History } from 'lucide-react';
import { Tooltip, TooltipTrigger, TooltipContent } from '@/components/ui/tooltip';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Link, Navigate } from 'react-router-dom';

const ROLES = ['admin', 'member', 'viewer'] as const;

export default function Admin() {
  const queryClient = useQueryClient();
  const { data: me } = useQuery({ queryKey: ['me'], queryFn: getMe });

  if (me && me.role !== 'admin') {
    return <Navigate to="/" replace />;
  }

  return (
    <div className="space-y-8">
      <h1 className="text-2xl font-bold">Admin</h1>
      <UsersSection queryClient={queryClient} />
      <SecretsSection queryClient={queryClient} />
      <PreviewSettingsSection queryClient={queryClient} />
      <PoliciesSection queryClient={queryClient} />
      <OrgPoliciesSection queryClient={queryClient} />
      <AgentSourcesSection queryClient={queryClient} />
      <IntakeSourcesSection queryClient={queryClient} />
      <SentrySourcesSection queryClient={queryClient} />
      <CronJobsSection queryClient={queryClient} />
    </div>
  );
}

function UsersSection({ queryClient }: { queryClient: ReturnType<typeof useQueryClient> }) {
  const { data: users, isLoading } = useQuery({
    queryKey: ['admin-users'],
    queryFn: listUsers,
  });

  const [repoDialogUser, setRepoDialogUser] = useState<string | null>(null);

  const roleMutation = useMutation({
    mutationFn: ({ login, role }: { login: string; role: string }) => setUserRole(login, role),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['admin-users'] });
    },
  });

  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <Users className="size-5" />
          Users
        </CardTitle>
      </CardHeader>
      <CardContent>
        {isLoading ? (
          <p className="text-muted-foreground text-sm">Loading users...</p>
        ) : !users?.length ? (
          <p className="text-muted-foreground text-sm">No users found.</p>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-sm">
              <thead>
                <tr className="border-b text-left text-xs uppercase tracking-wider text-muted-foreground">
                  <th className="pb-2 pr-4 font-medium">Login</th>
                  <th className="pb-2 pr-4 font-medium">Name</th>
                  <th className="pb-2 pr-4 font-medium">Role</th>
                  <th className="pb-2 font-medium">Repos</th>
                </tr>
              </thead>
              <tbody>
                {users.map((u) => (
                  <tr key={u.login} className="border-b border-border/50 hover:bg-secondary/40 transition-colors duration-100">
                    <td className="py-2 pr-4 font-mono">{u.login}</td>
                    <td className="py-2 pr-4">{u.name || '-'}</td>
                    <td className="py-2 pr-4">
                      <select
                        value={u.role}
                        onChange={(e) => roleMutation.mutate({ login: u.login, role: e.target.value })}
                        className="h-8 rounded-md border border-input bg-background px-2 text-sm"
                        disabled={roleMutation.isPending}
                      >
                        {ROLES.map((r) => (
                          <option key={r} value={r}>{r}</option>
                        ))}
                      </select>
                    </td>
                    <td className="py-2">
                      <Button
                        variant="outline"
                        size="sm"
                        onClick={() => setRepoDialogUser(u.login)}
                      >
                        <Settings className="size-3 mr-1" />
                        Manage
                      </Button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}

        {repoDialogUser && (
          <RepoPermissionsDialog
            login={repoDialogUser}
            onClose={() => setRepoDialogUser(null)}
          />
        )}
      </CardContent>
    </Card>
  );
}

function RepoPermissionsDialog({ login, onClose }: { login: string; onClose: () => void }) {
  const queryClient = useQueryClient();
  const [newRepo, setNewRepo] = useState('');

  const { data: repos, isLoading } = useQuery({
    queryKey: ['admin-user-repos', login],
    queryFn: () => getUserRepos(login),
  });

  const mutation = useMutation({
    mutationFn: (updatedRepos: string[]) => setUserRepos(login, updatedRepos),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['admin-user-repos', login] });
    },
  });

  const handleAdd = () => {
    const trimmed = newRepo.trim();
    if (!trimmed || repos?.includes(trimmed)) return;
    mutation.mutate([...(repos ?? []), trimmed]);
    setNewRepo('');
  };

  const handleRemove = (repo: string) => {
    mutation.mutate((repos ?? []).filter((r) => r !== repo));
  };

  return (
    <Dialog open onOpenChange={(open) => { if (!open) onClose(); }}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Repo permissions for {login}</DialogTitle>
          <DialogDescription>
            Manage which repositories this user can access.
          </DialogDescription>
        </DialogHeader>

        {isLoading ? (
          <p className="text-muted-foreground text-sm">Loading...</p>
        ) : (
          <div className="space-y-3">
            {repos && repos.length > 0 ? (
              <div className="flex flex-wrap gap-2">
                {repos.map((r) => (
                  <Badge key={r} variant="secondary" className="gap-1 pr-1">
                    {r}
                    <button
                      onClick={() => handleRemove(r)}
                      className="ml-1 rounded-full hover:bg-muted p-0.5"
                    >
                      <X className="size-3" />
                    </button>
                  </Badge>
                ))}
              </div>
            ) : (
              <p className="text-muted-foreground text-sm">No repos assigned.</p>
            )}

            <div className="flex gap-2">
              <Input
                placeholder="owner/repo"
                value={newRepo}
                onChange={(e) => setNewRepo(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') {
                    e.preventDefault();
                    handleAdd();
                  }
                }}
              />
              <Button size="sm" onClick={handleAdd} disabled={mutation.isPending || !newRepo.trim()}>
                <Plus className="size-4" />
              </Button>
            </div>
          </div>
        )}

        <DialogFooter>
          <Button variant="outline" onClick={onClose}>Close</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function PreviewSettingsSection({ queryClient }: { queryClient: ReturnType<typeof useQueryClient> }) {
  // null until the admin edits the field; until then it shows the saved value.
  const [draft, setDraft] = useState<string | null>(null);

  const { data: settings, isLoading } = useQuery({
    queryKey: ['admin-preview-settings'],
    queryFn: getPreviewSettings,
  });

  const mutation = useMutation({
    mutationFn: (minutes: number | null) => setPreviewSettings({ idle_timeout_minutes: minutes }),
    onSuccess: (data) => {
      queryClient.setQueryData(['admin-preview-settings'], data);
      setDraft(null);
    },
  });

  const saved = settings?.idle_timeout_minutes ?? null;
  const value = draft ?? (saved === null ? '' : String(saved));

  const handleSave = (e: React.FormEvent) => {
    e.preventDefault();
    const trimmed = value.trim();
    mutation.mutate(trimmed === '' ? null : Number(trimmed));
  };

  return (
    <Card data-testid="preview-settings">
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <Moon className="size-5" />
          Previews
        </CardTitle>
      </CardHeader>
      <CardContent className="space-y-4">
        {isLoading ? (
          <p className="text-muted-foreground text-sm">Loading preview settings...</p>
        ) : (
          <>
            <p className="text-sm" data-testid="preview-sleep-status">
              {saved === null
                ? 'Idle previews keep running until their PR closes.'
                : `Previews sleep after ${saved} minutes without requests, and their next request wakes them.`}
              {settings?.updated_by && (
                <span className="text-muted-foreground">
                  {' '}
                  Last changed by {settings.updated_by}
                  {settings.updated_at && ` on ${new Date(settings.updated_at).toLocaleDateString()}`}.
                </span>
              )}
            </p>
            <form onSubmit={handleSave} noValidate className="flex flex-wrap items-end gap-3">
              <div className="space-y-1.5">
                <Label htmlFor="preview-idle-timeout">Sleep after (minutes without requests)</Label>
                <Input
                  id="preview-idle-timeout"
                  type="number"
                  inputMode="numeric"
                  min={5}
                  placeholder="Never"
                  value={value}
                  onChange={(e) => setDraft(e.target.value)}
                  className="w-48"
                />
              </div>
              <Button type="submit" size="sm" disabled={mutation.isPending || draft === null}>
                Save
              </Button>
              {saved !== null && (
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  disabled={mutation.isPending}
                  onClick={() => mutation.mutate(null)}
                >
                  Never sleep
                </Button>
              )}
            </form>
            <p className="text-muted-foreground text-xs">
              Checked every 5 minutes, so the minimum is 5. Leave empty to never sleep previews.
            </p>
            {mutation.error && (
              <p className="text-destructive text-sm">{(mutation.error as Error).message}</p>
            )}
          </>
        )}
      </CardContent>
    </Card>
  );
}

function SecretsSection({ queryClient }: { queryClient: ReturnType<typeof useQueryClient> }) {
  const [showAdd, setShowAdd] = useState(false);
  const [deleteId, setDeleteId] = useState<number | null>(null);
  const [newSecret, setNewSecret] = useState({ repo: '', name: '', value: '' });

  const { data: secrets, isLoading } = useQuery({
    queryKey: ['admin-secrets'],
    queryFn: () => listSecrets(),
  });

  const createMutation = useMutation({
    mutationFn: (data: { repo: string; name: string; value: string }) => createSecret(data),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['admin-secrets'] });
      setShowAdd(false);
      setNewSecret({ repo: '', name: '', value: '' });
    },
  });

  const deleteMutation = useMutation({
    mutationFn: (id: number) => deleteSecret(id),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['admin-secrets'] });
      setDeleteId(null);
    },
  });

  const handleCreate = (e: React.FormEvent) => {
    e.preventDefault();
    createMutation.mutate(newSecret);
  };

  return (
    <Card>
      <CardHeader>
        <div className="flex items-center justify-between">
          <CardTitle className="flex items-center gap-2">
            <KeyRound className="size-5" />
            Secrets
          </CardTitle>
          <Button size="sm" onClick={() => setShowAdd(true)}>
            <Plus className="size-4 mr-1" />
            Add Secret
          </Button>
        </div>
      </CardHeader>
      <CardContent>
        {isLoading ? (
          <p className="text-muted-foreground text-sm">Loading secrets...</p>
        ) : !secrets?.length ? (
          <p className="text-muted-foreground text-sm">No secrets configured.</p>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-sm">
              <thead>
                <tr className="border-b text-left text-xs uppercase tracking-wider text-muted-foreground">
                  <th className="pb-2 pr-4 font-medium">Name</th>
                  <th className="pb-2 pr-4 font-medium">Repo</th>
                  <th className="pb-2 pr-4 font-medium">Created By</th>
                  <th className="pb-2 pr-4 font-medium">Created At</th>
                  <th className="pb-2 font-medium"></th>
                </tr>
              </thead>
              <tbody>
                {secrets.map((s) => (
                  <tr key={s.id} className="border-b border-border/50 hover:bg-secondary/40 transition-colors duration-100">
                    <td className="py-2 pr-4 font-mono">{s.name}</td>
                    <td className="py-2 pr-4">{s.repo}</td>
                    <td className="py-2 pr-4">{s.created_by ?? '-'}</td>
                    <td className="py-2 pr-4">
                      {new Date(s.created_at).toLocaleDateString()}
                    </td>
                    <td className="py-2">
                      <Button
                        variant="ghost"
                        size="sm"
                        onClick={() => setDeleteId(s.id)}
                        className="text-destructive hover:text-destructive"
                      >
                        <Trash2 className="size-4" />
                      </Button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}

        {/* Add Secret Dialog */}
        <Dialog open={showAdd} onOpenChange={setShowAdd}>
          <DialogContent>
            <DialogHeader>
              <DialogTitle>Add Secret</DialogTitle>
              <DialogDescription>
                Create a new secret for a repository. The value will be stored encrypted and cannot be viewed after creation.
              </DialogDescription>
            </DialogHeader>
            <form onSubmit={handleCreate} className="space-y-4">
              <div className="space-y-2">
                <Label htmlFor="secret-repo">Repository</Label>
                <Input
                  id="secret-repo"
                  placeholder="owner/repo"
                  value={newSecret.repo}
                  onChange={(e) => setNewSecret((s) => ({ ...s, repo: e.target.value }))}
                  required
                />
              </div>
              <div className="space-y-2">
                <Label htmlFor="secret-name">Secret Name</Label>
                <Input
                  id="secret-name"
                  placeholder="MY_SECRET_KEY"
                  value={newSecret.name}
                  onChange={(e) => setNewSecret((s) => ({ ...s, name: e.target.value }))}
                  required
                />
              </div>
              <div className="space-y-2">
                <Label htmlFor="secret-value">Value</Label>
                <Input
                  id="secret-value"
                  type="password"
                  placeholder="Secret value"
                  value={newSecret.value}
                  onChange={(e) => setNewSecret((s) => ({ ...s, value: e.target.value }))}
                  required
                />
              </div>
              <DialogFooter>
                <Button type="button" variant="outline" onClick={() => setShowAdd(false)}>
                  Cancel
                </Button>
                <Button type="submit" disabled={createMutation.isPending}>
                  {createMutation.isPending ? 'Creating...' : 'Create Secret'}
                </Button>
              </DialogFooter>
              {createMutation.isError && (
                <p className="text-destructive text-sm">
                  {(createMutation.error as Error).message}
                </p>
              )}
            </form>
          </DialogContent>
        </Dialog>

        {/* Delete Confirmation Dialog */}
        <Dialog open={deleteId !== null} onOpenChange={(open) => { if (!open) setDeleteId(null); }}>
          <DialogContent>
            <DialogHeader>
              <DialogTitle>Delete Secret</DialogTitle>
              <DialogDescription>
                Are you sure you want to delete this secret? This action cannot be undone.
              </DialogDescription>
            </DialogHeader>
            <DialogFooter>
              <Button variant="outline" onClick={() => setDeleteId(null)}>
                Cancel
              </Button>
              <Button
                variant="destructive"
                onClick={() => deleteId !== null && deleteMutation.mutate(deleteId)}
                disabled={deleteMutation.isPending}
              >
                {deleteMutation.isPending ? 'Deleting...' : 'Delete'}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      </CardContent>
    </Card>
  );
}

type ToolMode = 'none' | 'deny' | 'allow';
type NetworkMode = 'none' | 'allowlist' | 'denylist';

interface PolicyFormState {
  repo: string;
  protected_branches: string[];
  max_cost_usd: string;
  require_approval_above_usd: string;
  tool_mode: ToolMode;
  tool_list: string[];
  network_mode: NetworkMode;
  network_domains: string[];
}

const INITIAL_POLICY_FORM: PolicyFormState = {
  repo: '',
  protected_branches: ['main', 'master'],
  max_cost_usd: '',
  require_approval_above_usd: '',
  tool_mode: 'none',
  tool_list: [],
  network_mode: 'none',
  network_domains: [],
};

function TagListInput({
  items,
  onAdd,
  onRemove,
  placeholder,
  label,
}: {
  items: string[];
  onAdd: (item: string) => void;
  onRemove: (item: string) => void;
  placeholder: string;
  label?: string;
}) {
  const [input, setInput] = useState('');

  const handleAdd = () => {
    const trimmed = input.trim();
    if (!trimmed || items.includes(trimmed)) return;
    onAdd(trimmed);
    setInput('');
  };

  return (
    <div className="space-y-2">
      {label && <Label>{label}</Label>}
      {items.length > 0 && (
        <div className="flex flex-wrap gap-2">
          {items.map((item) => (
            <Badge key={item} variant="secondary" className="gap-1 pr-1">
              {item}
              <button
                type="button"
                onClick={() => onRemove(item)}
                className="ml-1 rounded-full hover:bg-muted p-0.5"
              >
                <X className="size-3" />
              </button>
            </Badge>
          ))}
        </div>
      )}
      <div className="flex gap-2">
        <Input
          placeholder={placeholder}
          value={input}
          onChange={(e) => setInput(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter') {
              e.preventDefault();
              handleAdd();
            }
          }}
        />
        <Button type="button" size="sm" onClick={handleAdd} disabled={!input.trim()}>
          <Plus className="size-4" />
        </Button>
      </div>
    </div>
  );
}

function applyPresetToForm(preset: PolicyPreset): Omit<PolicyFormState, 'repo'> {
  let tool_mode: ToolMode = 'none';
  let tool_list: string[] = [];
  if (preset.allowed_tools?.deny?.length) {
    tool_mode = 'deny';
    tool_list = preset.allowed_tools.deny;
  } else if (preset.allowed_tools?.allow?.length) {
    tool_mode = 'allow';
    tool_list = preset.allowed_tools.allow;
  }

  let network_mode: NetworkMode = 'none';
  let network_domains: string[] = [];
  const net = preset.network_egress;
  if (net) {
    if (net.denylist?.length) {
      network_mode = 'denylist';
      network_domains = net.denylist;
    } else if ((net.allowlist?.length) || (net.allow?.length)) {
      network_mode = 'allowlist';
      network_domains = net.allowlist ?? net.allow ?? [];
    }
  }

  return {
    protected_branches: preset.protected_branches,
    max_cost_usd: preset.max_cost_usd != null ? String(preset.max_cost_usd) : '',
    require_approval_above_usd: preset.require_approval_above_usd != null ? String(preset.require_approval_above_usd) : '',
    tool_mode,
    tool_list,
    network_mode,
    network_domains,
  };
}

function PoliciesSection({ queryClient }: { queryClient: ReturnType<typeof useQueryClient> }) {
  const [showAdd, setShowAdd] = useState(false);
  const [deleteId, setDeleteId] = useState<number | null>(null);
  const [newPolicy, setNewPolicy] = useState<PolicyFormState>({ ...INITIAL_POLICY_FORM });

  const { data: policies, isLoading } = useQuery({
    queryKey: ['admin-policies'],
    queryFn: () => listPolicies(),
  });

  const { data: presets } = useQuery({
    queryKey: ['policy-presets'],
    queryFn: () => listPresets(),
  });

  const createMutation = useMutation({
    mutationFn: (data: Parameters<typeof createPolicy>[0]) => createPolicy(data),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['admin-policies'] });
      setShowAdd(false);
      setNewPolicy({ ...INITIAL_POLICY_FORM });
    },
  });

  const deleteMutation = useMutation({
    mutationFn: (id: number) => deletePolicy(id),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['admin-policies'] });
      setDeleteId(null);
    },
  });

  const handleCreate = (e: React.FormEvent) => {
    e.preventDefault();

    let allowed_tools: { allow?: string[]; deny?: string[] } | undefined;
    if (newPolicy.tool_mode === 'allow' && newPolicy.tool_list.length > 0) {
      allowed_tools = { allow: newPolicy.tool_list };
    } else if (newPolicy.tool_mode === 'deny' && newPolicy.tool_list.length > 0) {
      allowed_tools = { deny: newPolicy.tool_list };
    }

    let network_egress: { allowlist?: string[]; denylist?: string[] } | undefined;
    if (newPolicy.network_mode === 'allowlist' && newPolicy.network_domains.length > 0) {
      network_egress = { allowlist: newPolicy.network_domains };
    } else if (newPolicy.network_mode === 'denylist' && newPolicy.network_domains.length > 0) {
      network_egress = { denylist: newPolicy.network_domains };
    }

    createMutation.mutate({
      repo: newPolicy.repo,
      protected_branches: newPolicy.protected_branches,
      max_cost_usd: newPolicy.max_cost_usd ? Number(newPolicy.max_cost_usd) : null,
      require_approval_above_usd: newPolicy.require_approval_above_usd ? Number(newPolicy.require_approval_above_usd) : null,
      allowed_tools,
      network_egress,
    });
  };

  const formatToolPolicy = (p: { allow?: string[]; deny?: string[] } | null) => {
    if (!p) return null;
    if (p.deny?.length) return { label: 'Denied', items: p.deny, variant: 'destructive' as const };
    if (p.allow?.length) return { label: 'Allow only', items: p.allow, variant: 'default' as const };
    return null;
  };

  const formatNetworkPolicy = (p: { allowlist?: string[]; denylist?: string[] } | null) => {
    if (!p) return null;
    if (p.denylist?.length) return { label: 'Denied', items: p.denylist, variant: 'destructive' as const };
    if (p.allowlist?.length) return { label: 'Allow only', items: p.allowlist, variant: 'default' as const };
    return null;
  };

  return (
    <Card>
      <CardHeader>
        <div className="flex items-center justify-between">
          <CardTitle className="flex items-center gap-2">
            <Shield className="size-5" />
            Repo Policies
          </CardTitle>
          <Button size="sm" onClick={() => setShowAdd(true)}>
            <Plus className="size-4 mr-1" />
            Add Policy
          </Button>
        </div>
      </CardHeader>
      <CardContent>
        {isLoading ? (
          <p className="text-muted-foreground text-sm">Loading policies...</p>
        ) : !policies?.length ? (
          <p className="text-muted-foreground text-sm">No policies configured.</p>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-sm">
              <thead>
                <tr className="border-b text-left text-xs uppercase tracking-wider text-muted-foreground">
                  <th className="pb-2 pr-4 font-medium">Repo</th>
                  <th className="pb-2 pr-4 font-medium">Protected Branches</th>
                  <th className="pb-2 pr-4 font-medium">Tools</th>
                  <th className="pb-2 pr-4 font-medium">Network</th>
                  <th className="pb-2 pr-4 font-medium">Max Cost</th>
                  <th className="pb-2 pr-4 font-medium">Created By</th>
                  <th className="pb-2 font-medium"></th>
                </tr>
              </thead>
              <tbody>
                {policies.map((p) => {
                  const toolInfo = formatToolPolicy(p.allowed_tools);
                  const netInfo = formatNetworkPolicy(p.network_egress);
                  return (
                    <tr key={p.id} className="border-b border-border/50 hover:bg-secondary/40 transition-colors duration-100">
                      <td className="py-2 pr-4 font-mono">{p.repo}</td>
                      <td className="py-2 pr-4">
                        <div className="flex flex-wrap gap-1">
                          {p.protected_branches?.map((b) => (
                            <Badge key={b} variant="secondary">{b}</Badge>
                          ))}
                        </div>
                      </td>
                      <td className="py-2 pr-4">
                        {toolInfo ? (
                          <div className="flex flex-wrap gap-1">
                            <span className="text-xs text-muted-foreground mr-1">{toolInfo.label}:</span>
                            {toolInfo.items.map((t) => (
                              <Badge key={t} variant={toolInfo.variant} className="text-xs">{t}</Badge>
                            ))}
                          </div>
                        ) : (
                          <span className="text-muted-foreground">-</span>
                        )}
                      </td>
                      <td className="py-2 pr-4">
                        {netInfo ? (
                          <div className="flex flex-wrap gap-1">
                            <span className="text-xs text-muted-foreground mr-1">{netInfo.label}:</span>
                            {netInfo.items.map((d) => (
                              <Badge key={d} variant={netInfo.variant} className="text-xs">{d}</Badge>
                            ))}
                          </div>
                        ) : (
                          <span className="text-muted-foreground">-</span>
                        )}
                      </td>
                      <td className="py-2 pr-4">
                        {p.max_cost_usd != null ? `$${p.max_cost_usd}` : '-'}
                      </td>
                      <td className="py-2 pr-4">{p.created_by ?? '-'}</td>
                      <td className="py-2">
                        <Button
                          variant="ghost"
                          size="sm"
                          onClick={() => setDeleteId(p.id)}
                          className="text-destructive hover:text-destructive"
                        >
                          <Trash2 className="size-4" />
                        </Button>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}

        {/* Add Policy Dialog */}
        <Dialog open={showAdd} onOpenChange={setShowAdd}>
          <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-lg">
            <DialogHeader>
              <DialogTitle>Add Policy</DialogTitle>
              <DialogDescription>
                Create a new policy for a repository to enforce branch protection, tool restrictions, network controls, and cost limits.
              </DialogDescription>
            </DialogHeader>
            <form onSubmit={handleCreate} className="space-y-4">
              <div className="space-y-2">
                <Label htmlFor="policy-repo">Repository</Label>
                <Input
                  id="policy-repo"
                  placeholder="owner/repo"
                  value={newPolicy.repo}
                  onChange={(e) => setNewPolicy((p) => ({ ...p, repo: e.target.value }))}
                  required
                />
              </div>

              {/* Preset Selector */}
              {presets && presets.length > 0 && (
                <div className="space-y-2">
                  <Label>Start from Preset</Label>
                  <select
                    value=""
                    onChange={(e) => {
                      const preset = presets.find((p) => p.name === e.target.value);
                      if (preset) {
                        setNewPolicy((prev) => ({ ...prev, ...applyPresetToForm(preset) }));
                      }
                    }}
                    className="h-9 w-full rounded-md border border-input bg-background px-3 text-sm"
                  >
                    <option value="">Custom (no preset)</option>
                    {presets.map((p) => (
                      <option key={p.name} value={p.name}>{p.name} - {p.description}</option>
                    ))}
                  </select>
                </div>
              )}

              {/* Protected Branches */}
              <TagListInput
                label="Protected Branches"
                items={newPolicy.protected_branches}
                onAdd={(b) => setNewPolicy((p) => ({ ...p, protected_branches: [...p.protected_branches, b] }))}
                onRemove={(b) => setNewPolicy((p) => ({ ...p, protected_branches: p.protected_branches.filter((x) => x !== b) }))}
                placeholder="branch name"
              />

              {/* Tool Policy */}
              <div className="space-y-2">
                <Label>Tool Restrictions</Label>
                <select
                  value={newPolicy.tool_mode}
                  onChange={(e) => setNewPolicy((p) => ({ ...p, tool_mode: e.target.value as ToolMode, tool_list: [] }))}
                  className="h-9 w-full rounded-md border border-input bg-background px-3 text-sm"
                >
                  <option value="none">No tool restrictions</option>
                  <option value="deny">Deny specific tools</option>
                  <option value="allow">Allow only specific tools</option>
                </select>
                {newPolicy.tool_mode !== 'none' && (
                  <TagListInput
                    items={newPolicy.tool_list}
                    onAdd={(t) => setNewPolicy((p) => ({ ...p, tool_list: [...p.tool_list, t] }))}
                    onRemove={(t) => setNewPolicy((p) => ({ ...p, tool_list: p.tool_list.filter((x) => x !== t) }))}
                    placeholder={newPolicy.tool_mode === 'deny' ? 'Tool name to deny (e.g. Bash)' : 'Tool name to allow (e.g. Read)'}
                  />
                )}
              </div>

              {/* Network Egress Policy */}
              <div className="space-y-2">
                <Label>Network Egress</Label>
                <select
                  value={newPolicy.network_mode}
                  onChange={(e) => setNewPolicy((p) => ({ ...p, network_mode: e.target.value as NetworkMode, network_domains: [] }))}
                  className="h-9 w-full rounded-md border border-input bg-background px-3 text-sm"
                >
                  <option value="none">No network restrictions</option>
                  <option value="denylist">Deny specific domains</option>
                  <option value="allowlist">Allow only specific domains</option>
                </select>
                {newPolicy.network_mode !== 'none' && (
                  <TagListInput
                    items={newPolicy.network_domains}
                    onAdd={(d) => setNewPolicy((p) => ({ ...p, network_domains: [...p.network_domains, d] }))}
                    onRemove={(d) => setNewPolicy((p) => ({ ...p, network_domains: p.network_domains.filter((x) => x !== d) }))}
                    placeholder={newPolicy.network_mode === 'denylist' ? 'Domain to deny (e.g. evil.com)' : 'Domain to allow (e.g. github.com)'}
                  />
                )}
              </div>

              {/* Cost Limits */}
              <div className="space-y-2">
                <Label htmlFor="policy-max-cost">Max Cost (USD)</Label>
                <Input
                  id="policy-max-cost"
                  type="number"
                  step="0.01"
                  min="0"
                  placeholder="Optional"
                  value={newPolicy.max_cost_usd}
                  onChange={(e) => setNewPolicy((p) => ({ ...p, max_cost_usd: e.target.value }))}
                />
              </div>
              <div className="space-y-2">
                <Label htmlFor="policy-approval-above">Require Approval Above (USD)</Label>
                <Input
                  id="policy-approval-above"
                  type="number"
                  step="0.01"
                  min="0"
                  placeholder="Optional"
                  value={newPolicy.require_approval_above_usd}
                  onChange={(e) => setNewPolicy((p) => ({ ...p, require_approval_above_usd: e.target.value }))}
                />
              </div>
              <DialogFooter>
                <Button type="button" variant="outline" onClick={() => setShowAdd(false)}>
                  Cancel
                </Button>
                <Button type="submit" disabled={createMutation.isPending}>
                  {createMutation.isPending ? 'Creating...' : 'Create Policy'}
                </Button>
              </DialogFooter>
              {createMutation.isError && (
                <p className="text-destructive text-sm">
                  {(createMutation.error as Error).message}
                </p>
              )}
            </form>
          </DialogContent>
        </Dialog>

        {/* Delete Confirmation Dialog */}
        <Dialog open={deleteId !== null} onOpenChange={(open) => { if (!open) setDeleteId(null); }}>
          <DialogContent>
            <DialogHeader>
              <DialogTitle>Delete Policy</DialogTitle>
              <DialogDescription>
                Are you sure you want to delete this policy? This action cannot be undone.
              </DialogDescription>
            </DialogHeader>
            <DialogFooter>
              <Button variant="outline" onClick={() => setDeleteId(null)}>
                Cancel
              </Button>
              <Button
                variant="destructive"
                onClick={() => deleteId !== null && deleteMutation.mutate(deleteId)}
                disabled={deleteMutation.isPending}
              >
                {deleteMutation.isPending ? 'Deleting...' : 'Delete'}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      </CardContent>
    </Card>
  );
}

interface OrgPolicyFormState {
  org: string;
  protected_branches: string[];
  max_cost_usd: string;
  require_approval_above_usd: string;
  tool_mode: ToolMode;
  tool_list: string[];
  network_mode: NetworkMode;
  network_domains: string[];
}

const INITIAL_ORG_POLICY_FORM: OrgPolicyFormState = {
  org: '',
  protected_branches: ['main', 'master'],
  max_cost_usd: '',
  require_approval_above_usd: '',
  tool_mode: 'none',
  tool_list: [],
  network_mode: 'none',
  network_domains: [],
};

function OrgPoliciesSection({ queryClient }: { queryClient: ReturnType<typeof useQueryClient> }) {
  const [showAdd, setShowAdd] = useState(false);
  const [deleteId, setDeleteId] = useState<number | null>(null);
  const [newPolicy, setNewPolicy] = useState<OrgPolicyFormState>({ ...INITIAL_ORG_POLICY_FORM });

  const { data: orgPolicies, isLoading } = useQuery({
    queryKey: ['admin-org-policies'],
    queryFn: () => listOrgPolicies(),
  });

  const { data: presets } = useQuery({
    queryKey: ['policy-presets'],
    queryFn: () => listPresets(),
  });

  const createMutation = useMutation({
    mutationFn: (data: Parameters<typeof createOrgPolicy>[0]) => createOrgPolicy(data),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['admin-org-policies'] });
      setShowAdd(false);
      setNewPolicy({ ...INITIAL_ORG_POLICY_FORM });
    },
  });

  const deleteMutation = useMutation({
    mutationFn: (id: number) => deleteOrgPolicy(id),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['admin-org-policies'] });
      setDeleteId(null);
    },
  });

  const handleCreate = (e: React.FormEvent) => {
    e.preventDefault();

    let allowed_tools: { allow?: string[]; deny?: string[] } | undefined;
    if (newPolicy.tool_mode === 'allow' && newPolicy.tool_list.length > 0) {
      allowed_tools = { allow: newPolicy.tool_list };
    } else if (newPolicy.tool_mode === 'deny' && newPolicy.tool_list.length > 0) {
      allowed_tools = { deny: newPolicy.tool_list };
    }

    let network_egress: { allowlist?: string[]; denylist?: string[] } | undefined;
    if (newPolicy.network_mode === 'allowlist' && newPolicy.network_domains.length > 0) {
      network_egress = { allowlist: newPolicy.network_domains };
    } else if (newPolicy.network_mode === 'denylist' && newPolicy.network_domains.length > 0) {
      network_egress = { denylist: newPolicy.network_domains };
    }

    createMutation.mutate({
      org: newPolicy.org,
      protected_branches: newPolicy.protected_branches,
      max_cost_usd: newPolicy.max_cost_usd ? Number(newPolicy.max_cost_usd) : null,
      require_approval_above_usd: newPolicy.require_approval_above_usd ? Number(newPolicy.require_approval_above_usd) : null,
      allowed_tools,
      network_egress,
    });
  };

  const formatToolPolicy = (p: { allow?: string[]; deny?: string[] } | null) => {
    if (!p) return null;
    if (p.deny?.length) return { label: 'Denied', items: p.deny, variant: 'destructive' as const };
    if (p.allow?.length) return { label: 'Allow only', items: p.allow, variant: 'default' as const };
    return null;
  };

  const formatNetworkPolicy = (p: { allowlist?: string[]; denylist?: string[] } | null) => {
    if (!p) return null;
    if (p.denylist?.length) return { label: 'Denied', items: p.denylist, variant: 'destructive' as const };
    if (p.allowlist?.length) return { label: 'Allow only', items: p.allowlist, variant: 'default' as const };
    return null;
  };

  return (
    <Card>
      <CardHeader>
        <div className="flex items-center justify-between">
          <CardTitle className="flex items-center gap-2">
            <Building className="size-5" />
            Org Policies
          </CardTitle>
          <Button size="sm" onClick={() => setShowAdd(true)}>
            <Plus className="size-4 mr-1" />
            Add Org Policy
          </Button>
        </div>
      </CardHeader>
      <CardContent>
        <p className="text-muted-foreground text-xs mb-4">
          Org policies apply as defaults to all repositories under the organization. Repo-level policies override org-level settings.
        </p>
        {isLoading ? (
          <p className="text-muted-foreground text-sm">Loading org policies...</p>
        ) : !orgPolicies?.length ? (
          <p className="text-muted-foreground text-sm">No org policies configured.</p>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-sm">
              <thead>
                <tr className="border-b text-left text-xs uppercase tracking-wider text-muted-foreground">
                  <th className="pb-2 pr-4 font-medium">Org</th>
                  <th className="pb-2 pr-4 font-medium">Protected Branches</th>
                  <th className="pb-2 pr-4 font-medium">Tools</th>
                  <th className="pb-2 pr-4 font-medium">Network</th>
                  <th className="pb-2 pr-4 font-medium">Max Cost</th>
                  <th className="pb-2 pr-4 font-medium">Created By</th>
                  <th className="pb-2 font-medium"></th>
                </tr>
              </thead>
              <tbody>
                {orgPolicies.map((p) => {
                  const toolInfo = formatToolPolicy(p.allowed_tools);
                  const netInfo = formatNetworkPolicy(p.network_egress);
                  return (
                    <tr key={p.id} className="border-b border-border/50 hover:bg-secondary/40 transition-colors duration-100">
                      <td className="py-2 pr-4 font-mono">{p.org}</td>
                      <td className="py-2 pr-4">
                        <div className="flex flex-wrap gap-1">
                          {p.protected_branches?.map((b) => (
                            <Badge key={b} variant="secondary">{b}</Badge>
                          ))}
                        </div>
                      </td>
                      <td className="py-2 pr-4">
                        {toolInfo ? (
                          <div className="flex flex-wrap gap-1">
                            <span className="text-xs text-muted-foreground mr-1">{toolInfo.label}:</span>
                            {toolInfo.items.map((t) => (
                              <Badge key={t} variant={toolInfo.variant} className="text-xs">{t}</Badge>
                            ))}
                          </div>
                        ) : (
                          <span className="text-muted-foreground">-</span>
                        )}
                      </td>
                      <td className="py-2 pr-4">
                        {netInfo ? (
                          <div className="flex flex-wrap gap-1">
                            <span className="text-xs text-muted-foreground mr-1">{netInfo.label}:</span>
                            {netInfo.items.map((d) => (
                              <Badge key={d} variant={netInfo.variant} className="text-xs">{d}</Badge>
                            ))}
                          </div>
                        ) : (
                          <span className="text-muted-foreground">-</span>
                        )}
                      </td>
                      <td className="py-2 pr-4">
                        {p.max_cost_usd != null ? `$${p.max_cost_usd}` : '-'}
                      </td>
                      <td className="py-2 pr-4">{p.created_by ?? '-'}</td>
                      <td className="py-2">
                        <Button
                          variant="ghost"
                          size="sm"
                          onClick={() => setDeleteId(p.id)}
                          className="text-destructive hover:text-destructive"
                        >
                          <Trash2 className="size-4" />
                        </Button>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}

        {/* Add Org Policy Dialog */}
        <Dialog open={showAdd} onOpenChange={setShowAdd}>
          <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-lg">
            <DialogHeader>
              <DialogTitle>Add Org Policy</DialogTitle>
              <DialogDescription>
                Create an organization-wide policy. These settings apply as defaults to all repos under the org and can be overridden per-repo.
              </DialogDescription>
            </DialogHeader>
            <form onSubmit={handleCreate} className="space-y-4">
              <div className="space-y-2">
                <Label htmlFor="org-policy-org">Organization</Label>
                <Input
                  id="org-policy-org"
                  placeholder="my-org"
                  value={newPolicy.org}
                  onChange={(e) => setNewPolicy((p) => ({ ...p, org: e.target.value }))}
                  required
                />
              </div>

              {/* Preset Selector */}
              {presets && presets.length > 0 && (
                <div className="space-y-2">
                  <Label>Start from Preset</Label>
                  <select
                    value=""
                    onChange={(e) => {
                      const preset = presets.find((pr) => pr.name === e.target.value);
                      if (preset) {
                        setNewPolicy((prev) => ({ ...prev, ...applyPresetToForm(preset) }));
                      }
                    }}
                    className="h-9 w-full rounded-md border border-input bg-background px-3 text-sm"
                  >
                    <option value="">Custom (no preset)</option>
                    {presets.map((pr) => (
                      <option key={pr.name} value={pr.name}>{pr.name} - {pr.description}</option>
                    ))}
                  </select>
                </div>
              )}

              {/* Protected Branches */}
              <TagListInput
                label="Protected Branches"
                items={newPolicy.protected_branches}
                onAdd={(b) => setNewPolicy((p) => ({ ...p, protected_branches: [...p.protected_branches, b] }))}
                onRemove={(b) => setNewPolicy((p) => ({ ...p, protected_branches: p.protected_branches.filter((x) => x !== b) }))}
                placeholder="branch name"
              />

              {/* Tool Policy */}
              <div className="space-y-2">
                <Label>Tool Restrictions</Label>
                <select
                  value={newPolicy.tool_mode}
                  onChange={(e) => setNewPolicy((p) => ({ ...p, tool_mode: e.target.value as ToolMode, tool_list: [] }))}
                  className="h-9 w-full rounded-md border border-input bg-background px-3 text-sm"
                >
                  <option value="none">No tool restrictions</option>
                  <option value="deny">Deny specific tools</option>
                  <option value="allow">Allow only specific tools</option>
                </select>
                {newPolicy.tool_mode !== 'none' && (
                  <TagListInput
                    items={newPolicy.tool_list}
                    onAdd={(t) => setNewPolicy((p) => ({ ...p, tool_list: [...p.tool_list, t] }))}
                    onRemove={(t) => setNewPolicy((p) => ({ ...p, tool_list: p.tool_list.filter((x) => x !== t) }))}
                    placeholder={newPolicy.tool_mode === 'deny' ? 'Tool name to deny (e.g. Bash)' : 'Tool name to allow (e.g. Read)'}
                  />
                )}
              </div>

              {/* Network Egress Policy */}
              <div className="space-y-2">
                <Label>Network Egress</Label>
                <select
                  value={newPolicy.network_mode}
                  onChange={(e) => setNewPolicy((p) => ({ ...p, network_mode: e.target.value as NetworkMode, network_domains: [] }))}
                  className="h-9 w-full rounded-md border border-input bg-background px-3 text-sm"
                >
                  <option value="none">No network restrictions</option>
                  <option value="denylist">Deny specific domains</option>
                  <option value="allowlist">Allow only specific domains</option>
                </select>
                {newPolicy.network_mode !== 'none' && (
                  <TagListInput
                    items={newPolicy.network_domains}
                    onAdd={(d) => setNewPolicy((p) => ({ ...p, network_domains: [...p.network_domains, d] }))}
                    onRemove={(d) => setNewPolicy((p) => ({ ...p, network_domains: p.network_domains.filter((x) => x !== d) }))}
                    placeholder={newPolicy.network_mode === 'denylist' ? 'Domain to deny (e.g. evil.com)' : 'Domain to allow (e.g. github.com)'}
                  />
                )}
              </div>

              {/* Cost Limits */}
              <div className="space-y-2">
                <Label htmlFor="org-policy-max-cost">Max Cost (USD)</Label>
                <Input
                  id="org-policy-max-cost"
                  type="number"
                  step="0.01"
                  min="0"
                  placeholder="Optional"
                  value={newPolicy.max_cost_usd}
                  onChange={(e) => setNewPolicy((p) => ({ ...p, max_cost_usd: e.target.value }))}
                />
              </div>
              <div className="space-y-2">
                <Label htmlFor="org-policy-approval-above">Require Approval Above (USD)</Label>
                <Input
                  id="org-policy-approval-above"
                  type="number"
                  step="0.01"
                  min="0"
                  placeholder="Optional"
                  value={newPolicy.require_approval_above_usd}
                  onChange={(e) => setNewPolicy((p) => ({ ...p, require_approval_above_usd: e.target.value }))}
                />
              </div>
              <DialogFooter>
                <Button type="button" variant="outline" onClick={() => setShowAdd(false)}>
                  Cancel
                </Button>
                <Button type="submit" disabled={createMutation.isPending}>
                  {createMutation.isPending ? 'Creating...' : 'Create Org Policy'}
                </Button>
              </DialogFooter>
              {createMutation.isError && (
                <p className="text-destructive text-sm">
                  {(createMutation.error as Error).message}
                </p>
              )}
            </form>
          </DialogContent>
        </Dialog>

        {/* Delete Confirmation Dialog */}
        <Dialog open={deleteId !== null} onOpenChange={(open) => { if (!open) setDeleteId(null); }}>
          <DialogContent>
            <DialogHeader>
              <DialogTitle>Delete Org Policy</DialogTitle>
              <DialogDescription>
                Are you sure you want to delete this org policy? This action cannot be undone.
              </DialogDescription>
            </DialogHeader>
            <DialogFooter>
              <Button variant="outline" onClick={() => setDeleteId(null)}>
                Cancel
              </Button>
              <Button
                variant="destructive"
                onClick={() => deleteId !== null && deleteMutation.mutate(deleteId)}
                disabled={deleteMutation.isPending}
              >
                {deleteMutation.isPending ? 'Deleting...' : 'Delete'}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      </CardContent>
    </Card>
  );
}


const SELECT_CLASS =
  'flex h-9 w-full rounded-md border border-input bg-transparent px-3 py-1 text-sm shadow-sm focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring';

const AGENT_PROVIDERS = [
  { value: 'openai-compatible', label: 'OpenAI-compatible endpoint' },
  { value: 'anthropic', label: 'Anthropic API key' },
  { value: 'anthropic-oauth', label: 'Claude OAuth token' },
  { value: 'openrouter', label: 'OpenRouter' },
];

interface AgentSourceForm {
  name: string;
  harness: AgentRuntime;
  provider: string;
  base_url: string;
  model: string;
  context_window: string;
  api_key: string;
}

const INITIAL_AGENT_SOURCE_FORM: AgentSourceForm = {
  name: '',
  harness: 'maki',
  provider: 'openai-compatible',
  base_url: '',
  model: '',
  context_window: '',
  api_key: '',
};

/** The request for an agent source form, or an error to show instead. */
function agentSourceInput(form: AgentSourceForm, creating: boolean): AgentSourceInput | string {
  if (!form.name.trim()) return 'Name the agent source';
  if (creating && !form.api_key.trim()) return 'An API key is required';
  const openai = form.provider === 'openai-compatible';
  if (openai && form.harness === 'claude') return 'Claude Code needs an Anthropic or OpenRouter provider';
  if (!openai && form.harness !== 'claude') return `${form.harness} needs an OpenAI-compatible provider`;
  const input: AgentSourceInput = {
    name: form.name.trim(),
    harness: form.harness,
    provider: form.provider,
    model: form.model.trim() || undefined,
    api_key: form.api_key.trim() || undefined,
  };
  if (openai) {
    if (!form.base_url.trim()) return 'Base URL is required';
    if (!form.model.trim()) return 'Model id is required';
    input.base_url = form.base_url.trim();
    if (form.context_window.trim()) {
      const n = Number(form.context_window.trim());
      if (!Number.isInteger(n) || n <= 0) return 'Context window must be a whole number of tokens';
      input.context_window = n;
    }
  }
  return input;
}

function AgentSourcesSection({ queryClient }: { queryClient: ReturnType<typeof useQueryClient> }) {
  const { data: sources, isLoading } = useQuery({ queryKey: ['agent-sources'], queryFn: listAgentSources });
  // null: closed; 'new': creating; a source: editing it
  const [editing, setEditing] = useState<AgentSource | 'new' | null>(null);
  const [form, setForm] = useState<AgentSourceForm>({ ...INITIAL_AGENT_SOURCE_FORM });
  const [formError, setFormError] = useState<string | null>(null);
  const [deleteId, setDeleteId] = useState<number | null>(null);

  const invalidate = () => {
    queryClient.invalidateQueries({ queryKey: ['agent-sources'] });
    queryClient.invalidateQueries({ queryKey: ['agent-source-choices'] });
    queryClient.invalidateQueries({ queryKey: ['admin-intake-sources'] });
  };
  const saveMutation = useMutation({
    mutationFn: ({ id, data }: { id: number | null; data: AgentSourceInput }) =>
      id === null ? createAgentSource(data) : updateAgentSource(id, data),
    onSuccess: () => {
      invalidate();
      setEditing(null);
    },
  });
  const deleteMutation = useMutation({
    mutationFn: deleteAgentSource,
    onSuccess: () => {
      invalidate();
      setDeleteId(null);
    },
  });

  const open = (source: AgentSource | 'new') => {
    setFormError(null);
    saveMutation.reset();
    setForm(
      source === 'new'
        ? { ...INITIAL_AGENT_SOURCE_FORM }
        : {
            name: source.name,
            harness: source.harness,
            provider: source.provider,
            base_url: source.base_url ?? '',
            model: source.model ?? '',
            context_window: source.context_window ? String(source.context_window) : '',
            api_key: '',
          },
    );
    setEditing(source);
  };

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    const creating = editing === 'new';
    const input = agentSourceInput(form, creating);
    if (typeof input === 'string') {
      setFormError(input);
      return;
    }
    setFormError(null);
    saveMutation.mutate({ id: creating || editing === null ? null : editing.id, data: input });
  };

  const openai = form.provider === 'openai-compatible';

  return (
    <Card data-testid="agent-sources">
      <CardHeader>
        <div className="flex items-center justify-between">
          <CardTitle className="flex items-center gap-2">
            <Bot className="size-5" />
            Agent Sources
          </CardTitle>
          <Button size="sm" onClick={() => open('new')}>
            <Plus className="size-4 mr-1" />
            Add Agent Source
          </Button>
        </div>
        <p className="text-sm text-muted-foreground">
          A harness and the model it runs on. Intake sources and new tasks can pick one; without
          one, tasks run Claude Code on the usual AI settings.
        </p>
      </CardHeader>
      <CardContent>
        {isLoading ? (
          <p className="text-muted-foreground text-sm">Loading agent sources...</p>
        ) : !sources?.length ? (
          <p className="text-muted-foreground text-sm">No agent sources yet.</p>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-sm">
              <thead>
                <tr className="border-b text-left text-xs uppercase tracking-wider text-muted-foreground">
                  <th className="pb-2 pr-4 font-medium">Name</th>
                  <th className="pb-2 pr-4 font-medium">Harness</th>
                  <th className="pb-2 pr-4 font-medium">Provider</th>
                  <th className="pb-2 pr-4 font-medium">Model</th>
                  <th className="pb-2 font-medium">Actions</th>
                </tr>
              </thead>
              <tbody>
                {sources.map((s) => (
                  <tr key={s.id} className="border-b border-border/50">
                    <td className="py-2 pr-4">{s.name}</td>
                    <td className="py-2 pr-4">
                      <Badge variant="secondary">{HARNESSES.find((h) => h.value === s.harness)?.label ?? s.harness}</Badge>
                    </td>
                    <td className="py-2 pr-4">{AGENT_PROVIDERS.find((p) => p.value === s.provider)?.label ?? s.provider}</td>
                    <td className="py-2 pr-4 font-mono text-xs">
                      {s.model ?? 'default'}
                      {s.base_url && <span className="text-muted-foreground"> at {s.base_url}</span>}
                    </td>
                    <td className="py-2">
                      <div className="flex gap-1">
                        <Button variant="ghost" size="sm" onClick={() => open(s)} aria-label={`Edit ${s.name}`}>
                          <Pencil className="size-4" />
                        </Button>
                        <Button variant="ghost" size="sm" onClick={() => setDeleteId(s.id)} aria-label={`Delete ${s.name}`}>
                          <Trash2 className="size-4" />
                        </Button>
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}

        <Dialog open={editing !== null} onOpenChange={(o) => { if (!o) setEditing(null); }}>
          <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-lg">
            <DialogHeader>
              <DialogTitle>{editing === 'new' ? 'Add Agent Source' : 'Edit Agent Source'}</DialogTitle>
              <DialogDescription>
                maki and omp run on an OpenAI-compatible endpoint; Claude Code on Anthropic or OpenRouter.
              </DialogDescription>
            </DialogHeader>
            <form onSubmit={handleSubmit} className="space-y-4">
              <div className="space-y-2">
                <Label htmlFor="agent-source-name">Name</Label>
                <Input
                  id="agent-source-name"
                  placeholder="Qwen · maki"
                  value={form.name}
                  onChange={(e) => setForm((f) => ({ ...f, name: e.target.value }))}
                />
              </div>
              <div className="grid grid-cols-2 gap-4">
                <div className="space-y-2">
                  <Label htmlFor="agent-source-harness">Harness</Label>
                  <select
                    id="agent-source-harness"
                    className={SELECT_CLASS}
                    value={form.harness}
                    onChange={(e) => {
                      const harness = e.target.value as AgentRuntime;
                      setForm((f) => ({
                        ...f,
                        harness,
                        provider: harness === 'claude' ? (f.provider === 'openai-compatible' ? 'anthropic' : f.provider) : 'openai-compatible',
                      }));
                    }}
                  >
                    {HARNESSES.map((h) => (
                      <option key={h.value} value={h.value}>{h.label}</option>
                    ))}
                  </select>
                </div>
                <div className="space-y-2">
                  <Label htmlFor="agent-source-provider">Provider</Label>
                  <select
                    id="agent-source-provider"
                    className={SELECT_CLASS}
                    value={form.provider}
                    onChange={(e) => setForm((f) => ({ ...f, provider: e.target.value }))}
                  >
                    {AGENT_PROVIDERS.filter((p) => (form.harness === 'claude') === (p.value !== 'openai-compatible')).map((p) => (
                      <option key={p.value} value={p.value}>{p.label}</option>
                    ))}
                  </select>
                </div>
              </div>
              {openai && (
                <div className="space-y-2">
                  <Label htmlFor="agent-source-base-url">Base URL</Label>
                  <Input
                    id="agent-source-base-url"
                    placeholder="https://llm.example.com/v1"
                    value={form.base_url}
                    onChange={(e) => setForm((f) => ({ ...f, base_url: e.target.value }))}
                  />
                </div>
              )}
              {form.provider !== 'anthropic-oauth' && (
                <div className="grid grid-cols-2 gap-4">
                  <div className="space-y-2">
                    <Label htmlFor="agent-source-model">Model{openai ? '' : ' (optional)'}</Label>
                    <Input
                      id="agent-source-model"
                      placeholder={openai ? 'qwen4-35b-a3b' : 'default'}
                      value={form.model}
                      onChange={(e) => setForm((f) => ({ ...f, model: e.target.value }))}
                    />
                  </div>
                  {openai && (
                    <div className="space-y-2">
                      <Label htmlFor="agent-source-context">Context window</Label>
                      <Input
                        id="agent-source-context"
                        inputMode="numeric"
                        placeholder="128000"
                        value={form.context_window}
                        onChange={(e) => setForm((f) => ({ ...f, context_window: e.target.value }))}
                      />
                    </div>
                  )}
                </div>
              )}
              <div className="space-y-2">
                <Label htmlFor="agent-source-key">
                  API key{editing !== 'new' && ' (leave blank to keep the stored one)'}
                </Label>
                <Input
                  id="agent-source-key"
                  type="password"
                  autoComplete="off"
                  value={form.api_key}
                  onChange={(e) => setForm((f) => ({ ...f, api_key: e.target.value }))}
                />
              </div>
              {(formError || saveMutation.isError) && (
                <p className="text-destructive text-sm">{formError ?? (saveMutation.error as Error).message}</p>
              )}
              <DialogFooter>
                <Button type="button" variant="outline" onClick={() => setEditing(null)}>
                  Cancel
                </Button>
                <Button type="submit" disabled={saveMutation.isPending}>
                  {saveMutation.isPending ? 'Saving...' : 'Save'}
                </Button>
              </DialogFooter>
            </form>
          </DialogContent>
        </Dialog>

        <Dialog open={deleteId !== null} onOpenChange={(o) => { if (!o) setDeleteId(null); }}>
          <DialogContent>
            <DialogHeader>
              <DialogTitle>Delete Agent Source</DialogTitle>
              <DialogDescription>
                Intake sources that use it go back to Claude Code on the global key. Tasks that ran
                with it can't take follow-ups afterwards.
              </DialogDescription>
            </DialogHeader>
            {deleteMutation.isError && (
              <p className="text-destructive text-sm">{(deleteMutation.error as Error).message}</p>
            )}
            <DialogFooter>
              <Button variant="outline" onClick={() => setDeleteId(null)}>Cancel</Button>
              <Button
                variant="destructive"
                onClick={() => deleteId !== null && deleteMutation.mutate(deleteId)}
                disabled={deleteMutation.isPending}
              >
                {deleteMutation.isPending ? 'Deleting...' : 'Delete'}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      </CardContent>
    </Card>
  );
}

interface IntakeFormState {
  name: string;
  provider: string;
  target_repo: string;
  target_base_branch: string;
  label_filter: string;
  run_as_user: string;
  poll_interval_secs: number;
  max_concurrent_tasks: number;
  auto_launch: boolean;
  allow_close_issue: boolean;
  /** An agent source id, or '' for the global key with Claude Code */
  agent_source_id: string;
  prompt_template: string;
  slack_channel_id: string;
  slack_bot_token: string;
}

const DEFAULT_PROMPT_TEMPLATE = `Implement the following based on this issue:

## {{title}}

{{body}}

Source: {{url}}

Please implement the changes, write tests if appropriate, and ensure the code compiles.`;

const INITIAL_INTAKE_FORM: IntakeFormState = {
  name: '',
  provider: 'github',
  target_repo: '',
  target_base_branch: 'main',
  label_filter: '',
  run_as_user: '',
  poll_interval_secs: 300,
  max_concurrent_tasks: 3,
  auto_launch: false,
  allow_close_issue: false,
  agent_source_id: '',
  prompt_template: DEFAULT_PROMPT_TEMPLATE,
  slack_channel_id: '',
  slack_bot_token: '',
};

function IntakeSourceDialog({
  mode,
  open,
  onOpenChange,
  form,
  setForm,
  onSubmit,
  mutation,
  hasSlackToken = false,
}: {
  mode: 'create' | 'edit';
  open: boolean;
  onOpenChange: (open: boolean) => void;
  hasSlackToken?: boolean;
  form: IntakeFormState;
  setForm: React.Dispatch<React.SetStateAction<IntakeFormState>>;
  onSubmit: (e: React.FormEvent) => void;
  mutation: { isPending: boolean; isError: boolean; error: Error | null };
}) {
  const isCreate = mode === 'create';
  const { data: agentSources } = useQuery({ queryKey: ['agent-sources'], queryFn: listAgentSources, enabled: open });
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>{isCreate ? 'Add Intake Source' : 'Edit Intake Source'}</DialogTitle>
          <DialogDescription>
            {isCreate
              ? 'Configure an external issue tracker to automatically poll and dispatch tasks.'
              : 'Update the configuration for this intake source.'}
          </DialogDescription>
        </DialogHeader>
        <form onSubmit={onSubmit} className="space-y-4">
          <div className="space-y-2">
            <Label htmlFor="intake-name">Name</Label>
            <Input
              id="intake-name"
              placeholder="My GitHub Issues"
              value={form.name}
              onChange={(e) => setForm((s) => ({ ...s, name: e.target.value }))}
              required
            />
          </div>
          <div className="space-y-2">
            <Label htmlFor="intake-provider">Provider</Label>
            <Select
              value={form.provider}
              onValueChange={(value) => setForm((s) => ({ ...s, provider: value }))}
            >
              <SelectTrigger className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="github">GitHub</SelectItem>
              </SelectContent>
            </Select>
          </div>
          <div className="space-y-2">
            <Label htmlFor="intake-repo">Target Repo</Label>
            <Input
              id="intake-repo"
              placeholder="owner/repo"
              value={form.target_repo}
              onChange={(e) => setForm((s) => ({ ...s, target_repo: e.target.value }))}
              required
            />
          </div>
          <div className="space-y-2">
            <Label htmlFor="intake-branch">Base Branch</Label>
            <Input
              id="intake-branch"
              placeholder="main"
              value={form.target_base_branch}
              onChange={(e) => setForm((s) => ({ ...s, target_base_branch: e.target.value }))}
            />
          </div>
          <div className="space-y-2">
            <div className="flex items-center gap-1.5">
              <Label htmlFor="intake-labels">Label Filter (comma-separated)</Label>
              <Tooltip>
                <TooltipTrigger asChild>
                  <Info className="h-4 w-4 text-muted-foreground cursor-help" />
                </TooltipTrigger>
                <TooltipContent side="right" className="max-w-xs text-left">
                  Only issues that have <strong>all</strong> of the specified labels will be picked up. Leave empty to match all issues.
                </TooltipContent>
              </Tooltip>
            </div>
            <Input
              id="intake-labels"
              placeholder="agent, auto-fix"
              value={form.label_filter}
              onChange={(e) => setForm((s) => ({ ...s, label_filter: e.target.value }))}
            />
          </div>
          <div className="space-y-2">
            <div className="flex items-center gap-1.5">
              <Label htmlFor="intake-user">Run As User</Label>
              <Tooltip>
                <TooltipTrigger asChild>
                  <Info className="h-4 w-4 text-muted-foreground cursor-help" />
                </TooltipTrigger>
                <TooltipContent side="right" className="max-w-xs text-left">
                  The Tekton user whose GitHub token reads this source's issues. Its tasks run on the
                  global AI key, never this user's own.
                </TooltipContent>
              </Tooltip>
            </div>
            <Input
              id="intake-user"
              placeholder="username"
              value={form.run_as_user}
              onChange={(e) => setForm((s) => ({ ...s, run_as_user: e.target.value }))}
              required
            />
          </div>
          <div className="space-y-2">
            <Label htmlFor="intake-interval">Poll Interval (seconds)</Label>
            <Input
              id="intake-interval"
              type="number"
              min={30}
              value={form.poll_interval_secs}
              onChange={(e) => setForm((s) => ({ ...s, poll_interval_secs: Number(e.target.value) }))}
            />
          </div>
          <div className="space-y-2">
            <div className="flex items-center gap-1.5">
              <Label htmlFor="intake-max-concurrent">Max Concurrent Tasks</Label>
              <Tooltip>
                <TooltipTrigger asChild>
                  <Info className="h-4 w-4 text-muted-foreground cursor-help" />
                </TooltipTrigger>
                <TooltipContent side="right" className="max-w-xs text-left">
                  Maximum number of tasks from this source that can be running or in review at the same time. New pending issues will wait until a slot opens up.
                </TooltipContent>
              </Tooltip>
            </div>
            <Input
              id="intake-max-concurrent"
              type="number"
              min={1}
              value={form.max_concurrent_tasks}
              onChange={(e) => setForm((s) => ({ ...s, max_concurrent_tasks: Number(e.target.value) }))}
            />
          </div>
          <div className="space-y-2">
            <Label htmlFor="intake-agent-source">Agent source</Label>
            <select
              id="intake-agent-source"
              className={SELECT_CLASS}
              value={form.agent_source_id}
              onChange={(e) => setForm((s) => ({ ...s, agent_source_id: e.target.value }))}
            >
              <option value="">Default: Claude Code on the global key</option>
              {agentSources?.map((a) => (
                <option key={a.id} value={String(a.id)}>{a.name}</option>
              ))}
            </select>
            <p className="text-xs text-muted-foreground">
              The harness and model every task from this source runs with.
            </p>
          </div>
          <div className="space-y-1">
            <div className="flex items-center gap-2">
              <input
                id="intake-auto-launch"
                type="checkbox"
                className="size-4 accent-primary"
                checked={form.auto_launch}
                onChange={(e) => setForm((s) => ({ ...s, auto_launch: e.target.checked }))}
              />
              <Label htmlFor="intake-auto-launch">Launch new issues automatically</Label>
            </div>
            <p className="text-xs text-muted-foreground">
              New issues skip the backlog and start as soon as a slot is free, without anyone
              moving them to Pending. The issue's text becomes the agent's prompt with no one
              reviewing it first, so use a label filter only trusted people can apply. On a new
              source, open issues that already match launch too, a few per poll, and there is no
              spending cap beyond the concurrency limit.
            </p>
          </div>
          <div className="space-y-1">
            <div className="flex items-center gap-2">
              <input
                id="intake-allow-close-issue"
                type="checkbox"
                className="size-4 accent-primary"
                checked={form.allow_close_issue}
                onChange={(e) => setForm((s) => ({ ...s, allow_close_issue: e.target.checked }))}
              />
              <Label htmlFor="intake-allow-close-issue">Let the agent close issues that need no change</Label>
            </div>
            <p className="text-xs text-muted-foreground">
              When the agent finds nothing to change (already fixed, can't reproduce, duplicate),
              Tekton comments its reason on the issue and closes it, as long as the task opened no
              pull request. Off, the reason only goes to the task chat and the issue stays open.
              GitHub sources only.
            </p>
          </div>
          <div className="space-y-2">
            <div className="flex items-center gap-1.5">
              <Label htmlFor="intake-prompt">Prompt Template</Label>
              <Tooltip>
                <TooltipTrigger asChild>
                  <Info className="h-4 w-4 text-muted-foreground cursor-help" />
                </TooltipTrigger>
                <TooltipContent side="right" className="max-w-xs text-left">
                  <p className="font-medium mb-1">Available placeholders:</p>
                  <ul className="space-y-0.5">
                    <li><code className="text-[10px]">{'{{number}}'}</code> — issue number/ID</li>
                    <li><code className="text-[10px]">{'{{title}}'}</code> — issue title</li>
                    <li><code className="text-[10px]">{'{{body}}'}</code> — issue body</li>
                    <li><code className="text-[10px]">{'{{url}}'}</code> — issue URL</li>
                    <li><code className="text-[10px]">{'{{labels}}'}</code> — comma-separated labels</li>
                    <li><code className="text-[10px]">{'{{repo}}'}</code> — target repository (owner/repo)</li>
                  </ul>
                </TooltipContent>
              </Tooltip>
            </div>
            <Textarea
              id="intake-prompt"
              placeholder=""
              value={form.prompt_template}
              onChange={(e) => setForm((s) => ({ ...s, prompt_template: e.target.value }))}
              rows={6}
            />
            <p className="text-xs text-muted-foreground">
              If the agent changes files, they're pushed and a PR is opened. For a report with no PR,
              tell the agent not to modify files.
            </p>
          </div>
          <div className="space-y-2">
            <div className="flex items-center gap-1.5">
              <Label htmlFor="intake-slack-channel">Slack Channel ID</Label>
              <Tooltip>
                <TooltipTrigger asChild>
                  <Info className="h-4 w-4 text-muted-foreground cursor-help" />
                </TooltipTrigger>
                <TooltipContent side="right" className="max-w-xs text-left">
                  When an issue from this source is picked up, a message is posted to this channel.
                  Status changes and the PR are posted in its thread. Find the ID under the channel's
                  details in Slack, and invite the bot to the channel.
                </TooltipContent>
              </Tooltip>
            </div>
            <Input
              id="intake-slack-channel"
              placeholder="C0123456789"
              value={form.slack_channel_id}
              onChange={(e) => setForm((s) => ({ ...s, slack_channel_id: e.target.value }))}
            />
            <p className="text-xs text-muted-foreground">
              Leave empty for no Slack messages{hasSlackToken ? ' (this also removes the bot token)' : ''}.
            </p>
          </div>
          {form.slack_channel_id.trim() !== '' && (
            <div className="space-y-2">
              <Label htmlFor="intake-slack-token">Slack Bot Token</Label>
              <Input
                id="intake-slack-token"
                type="password"
                autoComplete="off"
                placeholder={hasSlackToken ? 'Leave empty to keep the current token' : 'xoxb-...'}
                required={!hasSlackToken}
                value={form.slack_bot_token}
                onChange={(e) => setForm((s) => ({ ...s, slack_bot_token: e.target.value }))}
              />
              <p className="text-xs text-muted-foreground">Needs the chat:write scope.</p>
            </div>
          )}
          <DialogFooter>
            <Button type="button" variant="outline" onClick={() => onOpenChange(false)}>
              Cancel
            </Button>
            <Button type="submit" disabled={mutation.isPending}>
              {mutation.isPending
                ? (isCreate ? 'Creating...' : 'Saving...')
                : (isCreate ? 'Create Source' : 'Save Changes')}
            </Button>
          </DialogFooter>
          {mutation.isError && (
            <p className="text-destructive text-sm">
              {(mutation.error as Error).message}
            </p>
          )}
        </form>
      </DialogContent>
    </Dialog>
  );
}

function IntakeSourcesSection({ queryClient }: { queryClient: ReturnType<typeof useQueryClient> }) {
  const { data: me } = useQuery({ queryKey: ['me'], queryFn: getMe });
  const { data: agentSources } = useQuery({ queryKey: ['agent-sources'], queryFn: listAgentSources });
  const agentSourceNames = agentSources && new Map(agentSources.map((a) => [a.id, a.name]));
  const [showAdd, setShowAdd] = useState(false);
  const [editSource, setEditSource] = useState<IntakeSource | null>(null);
  const [editForm, setEditForm] = useState<IntakeFormState>({ ...INITIAL_INTAKE_FORM });
  const [deleteId, setDeleteId] = useState<number | null>(null);
  const [testSourceId, setTestSourceId] = useState<number | null>(null);
  const [issuesSourceId, setIssuesSourceId] = useState<number | null>(null);
  const [logsSourceId, setLogsSourceId] = useState<number | null>(null);
  const [newSource, setNewSource] = useState<IntakeFormState>({ ...INITIAL_INTAKE_FORM });

  const { data: sources, isLoading } = useQuery({
    queryKey: ['admin-intake-sources'],
    queryFn: listIntakeSources,
  });

  const createMutation = useMutation({
    mutationFn: (data: Parameters<typeof createIntakeSource>[0]) => createIntakeSource(data),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['admin-intake-sources'] });
      setShowAdd(false);
      setNewSource({ ...INITIAL_INTAKE_FORM });
    },
  });

  const deleteMutation = useMutation({
    mutationFn: (id: number) => deleteIntakeSource(id),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['admin-intake-sources'] });
      setDeleteId(null);
    },
  });

  const toggleMutation = useMutation({
    mutationFn: (id: number) => toggleIntakeSource(id),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['admin-intake-sources'] });
    },
  });

  const updateMutation = useMutation({
    mutationFn: ({ id, data }: { id: number; data: Record<string, unknown> }) => updateIntakeSource(id, data),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['admin-intake-sources'] });
      setEditSource(null);
    },
  });

  const openEdit = (s: IntakeSource) => {
    setEditSource(s);
    setEditForm({
      name: s.name,
      provider: s.provider,
      target_repo: s.target_repo,
      target_base_branch: s.target_base_branch,
      label_filter: s.label_filter.join(', '),
      run_as_user: s.run_as_user,
      poll_interval_secs: s.poll_interval_secs,
      max_concurrent_tasks: s.max_concurrent_tasks,
      auto_launch: s.auto_launch,
      allow_close_issue: s.allow_close_issue,
      agent_source_id: s.agent_source_id === null ? '' : String(s.agent_source_id),
      prompt_template: s.prompt_template ?? DEFAULT_PROMPT_TEMPLATE,
      slack_channel_id: s.slack_channel_id ?? '',
      slack_bot_token: '',
    });
  };

  const handleUpdate = (e: React.FormEvent) => {
    e.preventDefault();
    if (!editSource) return;
    const labels = editForm.label_filter.split(',').map((l) => l.trim()).filter(Boolean);
    const data: Record<string, unknown> = {
      name: editForm.name,
      provider: editForm.provider,
      target_repo: editForm.target_repo,
      target_base_branch: editForm.target_base_branch || 'main',
      label_filter: labels.length ? labels : [],
      prompt_template: (editForm.prompt_template && editForm.prompt_template !== DEFAULT_PROMPT_TEMPLATE) ? editForm.prompt_template : null,
      run_as_user: editForm.run_as_user,
      poll_interval_secs: editForm.poll_interval_secs,
      max_concurrent_tasks: editForm.max_concurrent_tasks,
      auto_launch: editForm.auto_launch,
      allow_close_issue: editForm.allow_close_issue,
      // 0 goes back to the global key with Claude Code
      agent_source_id: editForm.agent_source_id ? Number(editForm.agent_source_id) : 0,
      slack_channel_id: editForm.slack_channel_id.trim(),
      slack_bot_token: editForm.slack_bot_token.trim() || undefined,
    };
    updateMutation.mutate({ id: editSource.id, data });
  };

  const handleCreate = (e: React.FormEvent) => {
    e.preventDefault();
    const labels = newSource.label_filter.split(',').map((l) => l.trim()).filter(Boolean);
    createMutation.mutate({
      name: newSource.name,
      provider: newSource.provider,
      target_repo: newSource.target_repo,
      target_base_branch: newSource.target_base_branch || 'main',
      label_filter: labels.length ? labels : undefined,
      prompt_template: (newSource.prompt_template && newSource.prompt_template !== DEFAULT_PROMPT_TEMPLATE) ? newSource.prompt_template : undefined,
      run_as_user: newSource.run_as_user,
      poll_interval_secs: newSource.poll_interval_secs,
      max_concurrent_tasks: newSource.max_concurrent_tasks,
      auto_launch: newSource.auto_launch,
      allow_close_issue: newSource.allow_close_issue,
      agent_source_id: newSource.agent_source_id ? Number(newSource.agent_source_id) : undefined,
      slack_channel_id: newSource.slack_channel_id.trim() || undefined,
      slack_bot_token: newSource.slack_bot_token.trim() || undefined,
    });
  };

  return (
    <Card>
      <CardHeader>
        <div className="flex items-center justify-between">
          <CardTitle className="flex items-center gap-2">
            <Zap className="size-5" />
            Intake Sources
          </CardTitle>
          <Button size="sm" onClick={() => { setNewSource({ ...INITIAL_INTAKE_FORM, run_as_user: me?.login ?? '' }); setShowAdd(true); }}>
            <Plus className="size-4 mr-1" />
            Add Source
          </Button>
        </div>
      </CardHeader>
      <CardContent>
        {isLoading ? (
          <p className="text-muted-foreground text-sm">Loading intake sources...</p>
        ) : !sources?.length ? (
          <p className="text-muted-foreground text-sm">No intake sources configured.</p>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-sm">
              <thead>
                <tr className="border-b text-left text-xs uppercase tracking-wider text-muted-foreground">
                  <th className="pb-2 pr-4 font-medium">Name</th>
                  <th className="pb-2 pr-4 font-medium">Provider</th>
                  <th className="pb-2 pr-4 font-medium">Target Repo</th>
                  <th className="pb-2 pr-4 font-medium">Enabled</th>
                  <th className="pb-2 pr-4 font-medium">Poll Interval</th>
                  <th className="pb-2 pr-4 font-medium">Run As</th>
                  <th className="pb-2 font-medium">Actions</th>
                </tr>
              </thead>
              <tbody>
                {sources.map((s) => (
                  <tr key={s.id} className="border-b border-border/50 hover:bg-secondary/40 transition-colors duration-100">
                    <td className="py-2 pr-4 font-mono">{s.name}</td>
                    <td className="py-2 pr-4">
                      <div className="flex gap-1">
                        <Badge variant="secondary">{s.provider}</Badge>
                        {s.auto_launch && (
                          <Badge variant="outline" title="New issues start without being moved to Pending">Auto</Badge>
                        )}
                        {s.allow_close_issue && (
                          <Badge variant="outline" title="The agent may close issues that need no change">Closes</Badge>
                        )}
                        {s.agent_source_id !== null && (
                          <Badge variant="outline" title="Tasks run with this agent source">
                            {agentSourceNames?.get(s.agent_source_id) ?? `agent source ${s.agent_source_id}`}
                          </Badge>
                        )}
                        {s.slack_channel_id && s.has_slack_token && (
                          <Badge variant="outline" title={`Posts to Slack channel ${s.slack_channel_id}`}>Slack</Badge>
                        )}
                      </div>
                    </td>
                    <td className="py-2 pr-4 font-mono">{s.target_repo}</td>
                    <td className="py-2 pr-4">
                      <Badge
                        variant={s.enabled ? 'default' : 'outline'}
                        className="cursor-pointer"
                        onClick={() => toggleMutation.mutate(s.id)}
                      >
                        {s.enabled ? 'On' : 'Off'}
                      </Badge>
                    </td>
                    <td className="py-2 pr-4">{s.poll_interval_secs}s</td>
                    <td className="py-2 pr-4">{s.run_as_user}</td>
                    <td className="py-2">
                      <div className="flex gap-1">
                        <Button variant="ghost" size="sm" onClick={() => openEdit(s)} title="Edit">
                          <Pencil className="size-4" />
                        </Button>
                        <Button variant="ghost" size="sm" onClick={() => setTestSourceId(s.id)} title="Test Poll">
                          <FlaskConical className="size-4" />
                        </Button>
                        <Button variant="ghost" size="sm" onClick={() => setIssuesSourceId(s.id)} title="View Issues">
                          <Eye className="size-4" />
                        </Button>
                        <Button variant="ghost" size="sm" onClick={() => setLogsSourceId(s.id)} title="View Logs">
                          <ScrollText className="size-4" />
                        </Button>
                        <Button
                          variant="ghost"
                          size="sm"
                          onClick={() => setDeleteId(s.id)}
                          className="text-destructive hover:text-destructive"
                          title="Delete"
                        >
                          <Trash2 className="size-4" />
                        </Button>
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}

        {/* Add Source Dialog */}
        <IntakeSourceDialog
          mode="create"
          open={showAdd}
          onOpenChange={setShowAdd}
          form={newSource}
          setForm={setNewSource}
          onSubmit={handleCreate}
          mutation={createMutation}
        />

        {/* Delete Confirmation Dialog */}
        <Dialog open={deleteId !== null} onOpenChange={(open) => { if (!open) setDeleteId(null); }}>
          <DialogContent>
            <DialogHeader>
              <DialogTitle>Delete Intake Source</DialogTitle>
              <DialogDescription>
                Are you sure you want to delete this intake source? This action cannot be undone.
              </DialogDescription>
            </DialogHeader>
            <DialogFooter>
              <Button variant="outline" onClick={() => setDeleteId(null)}>
                Cancel
              </Button>
              <Button
                variant="destructive"
                onClick={() => deleteId !== null && deleteMutation.mutate(deleteId)}
                disabled={deleteMutation.isPending}
              >
                {deleteMutation.isPending ? 'Deleting...' : 'Delete'}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>

        {/* Edit Source Dialog */}
        <IntakeSourceDialog
          mode="edit"
          open={editSource !== null}
          onOpenChange={(open) => { if (!open) setEditSource(null); }}
          form={editForm}
          setForm={setEditForm}
          onSubmit={handleUpdate}
          mutation={updateMutation}
          hasSlackToken={editSource?.has_slack_token ?? false}
        />

        {/* Test Poll Dialog */}
        {testSourceId !== null && (
          <TestPollDialog sourceId={testSourceId} onClose={() => setTestSourceId(null)} />
        )}

        {/* View Issues Dialog */}
        {issuesSourceId !== null && (
          <IntakeIssuesDialog sourceId={issuesSourceId} onClose={() => setIssuesSourceId(null)} />
        )}

        {/* View Logs Dialog */}
        {logsSourceId !== null && (
          <IntakeLogsDialog sourceId={logsSourceId} onClose={() => setLogsSourceId(null)} />
        )}
      </CardContent>
    </Card>
  );
}

function TestPollDialog({ sourceId, onClose }: { sourceId: number; onClose: () => void }) {
  const testMutation = useMutation({
    mutationFn: () => testPollSource(sourceId),
  });

  return (
    <Dialog open onOpenChange={(open) => { if (!open) onClose(); }}>
      <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>Test Poll</DialogTitle>
          <DialogDescription>
            Dry-run poll to see which issues would be imported.
          </DialogDescription>
        </DialogHeader>
        {!testMutation.data && !testMutation.isPending && !testMutation.isError && (
          <Button onClick={() => testMutation.mutate()}>Run Test Poll</Button>
        )}
        {testMutation.isPending && (
          <p className="text-muted-foreground text-sm">Polling...</p>
        )}
        {testMutation.isError && (
          <p className="text-destructive text-sm">{(testMutation.error as Error).message}</p>
        )}
        {testMutation.data && (
          testMutation.data.length === 0 ? (
            <p className="text-muted-foreground text-sm">No matching issues found.</p>
          ) : (
            <div className="overflow-x-auto">
              <table className="w-full text-sm">
                <thead>
                  <tr className="border-b text-left text-xs uppercase tracking-wider text-muted-foreground">
                    <th className="pb-2 pr-4 font-medium">Title</th>
                    <th className="pb-2 pr-4 font-medium">Labels</th>
                    <th className="pb-2 font-medium">URL</th>
                  </tr>
                </thead>
                <tbody>
                  {testMutation.data.map((issue, i) => (
                    <tr key={i} className="border-b border-border/50">
                      <td className="py-2 pr-4">{issue.title}</td>
                      <td className="py-2 pr-4">
                        <div className="flex flex-wrap gap-1">
                          {issue.labels.map((l) => (
                            <Badge key={l} variant="secondary" className="text-xs">{l}</Badge>
                          ))}
                        </div>
                      </td>
                      <td className="py-2">
                        {issue.url ? (
                          <a href={issue.url} target="_blank" rel="noopener noreferrer" className="text-primary underline text-xs">
                            Link
                          </a>
                        ) : '-'}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )
        )}
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>Close</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function IntakeIssuesDialog({ sourceId, onClose }: { sourceId: number; onClose: () => void }) {
  const { data: issues, isLoading } = useQuery({
    queryKey: ['admin-intake-issues', sourceId],
    queryFn: () => listIntakeIssues(sourceId),
  });

  return (
    <Dialog open onOpenChange={(open) => { if (!open) onClose(); }}>
      <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>Intake Issues</DialogTitle>
          <DialogDescription>
            Issues imported from this source.
          </DialogDescription>
        </DialogHeader>
        {isLoading ? (
          <p className="text-muted-foreground text-sm">Loading...</p>
        ) : !issues?.length ? (
          <p className="text-muted-foreground text-sm">No issues found.</p>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-sm">
              <thead>
                <tr className="border-b text-left text-xs uppercase tracking-wider text-muted-foreground">
                  <th className="pb-2 pr-4 font-medium">Title</th>
                  <th className="pb-2 pr-4 font-medium">Status</th>
                  <th className="pb-2 pr-4 font-medium">Task</th>
                  <th className="pb-2 pr-4 font-medium">Labels</th>
                  <th className="pb-2 font-medium">Created</th>
                </tr>
              </thead>
              <tbody>
                {issues.map((issue) => (
                  <tr key={issue.id} className="border-b border-border/50">
                    <td className="py-2 pr-4">
                      {issue.external_url ? (
                        <a href={issue.external_url} target="_blank" rel="noopener noreferrer" className="text-primary underline">
                          {issue.external_title}
                        </a>
                      ) : issue.external_title}
                    </td>
                    <td className="py-2 pr-4">
                      <Badge variant={issue.status === 'created' ? 'default' : issue.status === 'error' ? 'destructive' : 'secondary'}>
                        {issue.status}
                      </Badge>
                    </td>
                    <td className="py-2 pr-4 font-mono text-xs">{issue.task_id ?? '-'}</td>
                    <td className="py-2 pr-4">
                      <div className="flex flex-wrap gap-1">
                        {issue.external_labels.map((l) => (
                          <Badge key={l} variant="outline" className="text-xs">{l}</Badge>
                        ))}
                      </div>
                    </td>
                    <td className="py-2 text-xs">{new Date(issue.created_at).toLocaleDateString()}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>Close</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function IntakeLogsDialog({ sourceId, onClose }: { sourceId: number; onClose: () => void }) {
  const { data: logs, isLoading } = useQuery({
    queryKey: ['admin-intake-logs', sourceId],
    queryFn: () => listIntakeLogs(sourceId),
  });

  return (
    <Dialog open onOpenChange={(open) => { if (!open) onClose(); }}>
      <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>Poll Logs</DialogTitle>
          <DialogDescription>
            Recent polling activity for this source.
          </DialogDescription>
        </DialogHeader>
        {isLoading ? (
          <p className="text-muted-foreground text-sm">Loading...</p>
        ) : !logs?.length ? (
          <p className="text-muted-foreground text-sm">No poll logs yet.</p>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-sm">
              <thead>
                <tr className="border-b text-left text-xs uppercase tracking-wider text-muted-foreground">
                  <th className="pb-2 pr-4 font-medium">Polled At</th>
                  <th className="pb-2 pr-4 font-medium">Found</th>
                  <th className="pb-2 pr-4 font-medium">Created</th>
                  <th className="pb-2 pr-4 font-medium">Skipped</th>
                  <th className="pb-2 pr-4 font-medium">Duration</th>
                  <th className="pb-2 font-medium">Error</th>
                </tr>
              </thead>
              <tbody>
                {logs.map((log) => (
                  <tr key={log.id} className="border-b border-border/50">
                    <td className="py-2 pr-4 text-xs">{new Date(log.polled_at).toLocaleString()}</td>
                    <td className="py-2 pr-4">{log.issues_found}</td>
                    <td className="py-2 pr-4">{log.issues_created}</td>
                    <td className="py-2 pr-4">{log.issues_skipped}</td>
                    <td className="py-2 pr-4">{log.duration_ms != null ? `${log.duration_ms}ms` : '-'}</td>
                    <td className="py-2">
                      {log.error_message ? (
                        <span className="text-destructive text-xs">{log.error_message}</span>
                      ) : (
                        <span className="text-muted-foreground">-</span>
                      )}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>Close</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

interface SentryFormState {
  name: string;
  sentry_org: string;
  sentry_projects: string;
  environments: string;
  auth_token: string;
  target_repo: string;
  labels: string;
  run_as_user: string;
}

const INITIAL_SENTRY_FORM: SentryFormState = {
  name: '',
  sentry_org: '',
  sentry_projects: '',
  environments: 'production',
  auth_token: '',
  target_repo: '',
  labels: 'Sentry Alert',
  run_as_user: '',
};

const splitList = (value: string) => value.split(',').map((v) => v.trim()).filter(Boolean);

function sentryFormToInput(form: SentryFormState): SentrySourceInput {
  return {
    name: form.name,
    sentry_org: form.sentry_org,
    sentry_projects: splitList(form.sentry_projects),
    environments: splitList(form.environments),
    auth_token: form.auth_token || undefined,
    target_repo: form.target_repo,
    labels: splitList(form.labels),
    run_as_user: form.run_as_user,
  };
}

function SentrySourceDialog({
  mode,
  open,
  onOpenChange,
  form,
  setForm,
  onSubmit,
  mutation,
}: {
  mode: 'create' | 'edit';
  open: boolean;
  onOpenChange: (open: boolean) => void;
  form: SentryFormState;
  setForm: React.Dispatch<React.SetStateAction<SentryFormState>>;
  onSubmit: (e: React.FormEvent) => void;
  mutation: { isPending: boolean; isError: boolean; error: Error | null };
}) {
  const isCreate = mode === 'create';
  const field = (key: keyof SentryFormState) => ({
    value: form[key],
    onChange: (e: React.ChangeEvent<HTMLInputElement>) => setForm((s) => ({ ...s, [key]: e.target.value })),
  });
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>{isCreate ? 'Add Sentry Source' : 'Edit Sentry Source'}</DialogTitle>
          <DialogDescription>
            New unresolved Sentry issues become GitHub issues with these labels. Point a GitHub intake
            source at the same labels to feed them into intake.
          </DialogDescription>
        </DialogHeader>
        <form onSubmit={onSubmit} className="space-y-4">
          <div className="space-y-2">
            <Label htmlFor="sentry-name">Name</Label>
            <Input id="sentry-name" placeholder="Production errors" required {...field('name')} />
          </div>
          <div className="space-y-2">
            <Label htmlFor="sentry-org">Sentry Org</Label>
            <Input id="sentry-org" placeholder="my-org" required {...field('sentry_org')} />
          </div>
          <div className="space-y-2">
            <Label htmlFor="sentry-projects">Projects (comma-separated, empty for all)</Label>
            <Input id="sentry-projects" placeholder="backend, frontend" {...field('sentry_projects')} />
          </div>
          <div className="space-y-2">
            <Label htmlFor="sentry-environments">Environments (comma-separated, empty for all)</Label>
            <Input id="sentry-environments" placeholder="production" {...field('environments')} />
          </div>
          <div className="space-y-2">
            <Label htmlFor="sentry-token">Auth Token</Label>
            <Input
              id="sentry-token"
              type="password"
              autoComplete="off"
              placeholder={isCreate ? 'Read access to issues and events' : 'Leave empty to keep the current token'}
              required={isCreate}
              {...field('auth_token')}
            />
          </div>
          <div className="space-y-2">
            <Label htmlFor="sentry-repo">Target Repo</Label>
            <Input id="sentry-repo" placeholder="owner/repo" required {...field('target_repo')} />
          </div>
          <div className="space-y-2">
            <Label htmlFor="sentry-labels">GitHub Labels (comma-separated)</Label>
            <Input id="sentry-labels" placeholder="Sentry Alert" {...field('labels')} />
          </div>
          <div className="space-y-2">
            <Label htmlFor="sentry-user">Run As User</Label>
            <Input id="sentry-user" placeholder="username" required {...field('run_as_user')} />
            <p className="text-xs text-muted-foreground">Issues are opened with this user's GitHub token.</p>
          </div>
          <DialogFooter>
            <Button type="button" variant="outline" onClick={() => onOpenChange(false)}>
              Cancel
            </Button>
            <Button type="submit" disabled={mutation.isPending}>
              {mutation.isPending
                ? (isCreate ? 'Creating...' : 'Saving...')
                : (isCreate ? 'Create Source' : 'Save Changes')}
            </Button>
          </DialogFooter>
          {mutation.isError && (
            <p className="text-destructive text-sm">{(mutation.error as Error).message}</p>
          )}
        </form>
      </DialogContent>
    </Dialog>
  );
}

function SentrySourcesSection({ queryClient }: { queryClient: ReturnType<typeof useQueryClient> }) {
  const { data: me } = useQuery({ queryKey: ['me'], queryFn: getMe });
  const [showAdd, setShowAdd] = useState(false);
  const [newSource, setNewSource] = useState<SentryFormState>({ ...INITIAL_SENTRY_FORM });
  const [editSource, setEditSource] = useState<SentrySource | null>(null);
  const [editForm, setEditForm] = useState<SentryFormState>({ ...INITIAL_SENTRY_FORM });
  const [deleteId, setDeleteId] = useState<number | null>(null);
  const [testSourceId, setTestSourceId] = useState<number | null>(null);
  const [issuesSourceId, setIssuesSourceId] = useState<number | null>(null);

  const { data: sources, isLoading } = useQuery({
    queryKey: ['admin-sentry-sources'],
    queryFn: listSentrySources,
  });
  const invalidate = () => queryClient.invalidateQueries({ queryKey: ['admin-sentry-sources'] });

  const createMutation = useMutation({
    mutationFn: createSentrySource,
    onSuccess: () => {
      invalidate();
      setShowAdd(false);
    },
  });
  const updateMutation = useMutation({
    mutationFn: ({ id, data }: { id: number; data: SentrySourceInput }) => updateSentrySource(id, data),
    onSuccess: () => {
      invalidate();
      setEditSource(null);
    },
  });
  const deleteMutation = useMutation({
    mutationFn: deleteSentrySource,
    onSuccess: () => {
      invalidate();
      setDeleteId(null);
    },
  });
  const toggleMutation = useMutation({ mutationFn: toggleSentrySource, onSuccess: invalidate });

  const openEdit = (s: SentrySource) => {
    setEditSource(s);
    setEditForm({
      name: s.name,
      sentry_org: s.sentry_org,
      sentry_projects: s.sentry_projects.join(', '),
      environments: s.environments.join(', '),
      auth_token: '',
      target_repo: s.target_repo,
      labels: s.labels.join(', '),
      run_as_user: s.run_as_user,
    });
  };

  return (
    <Card>
      <CardHeader>
        <div className="flex items-center justify-between">
          <CardTitle className="flex items-center gap-2">
            <Bug className="size-5" />
            Sentry Sources
          </CardTitle>
          <Button size="sm" onClick={() => { setNewSource({ ...INITIAL_SENTRY_FORM, run_as_user: me?.login ?? '' }); setShowAdd(true); }}>
            <Plus className="size-4 mr-1" />
            Add Sentry Source
          </Button>
        </div>
      </CardHeader>
      <CardContent>
        {isLoading ? (
          <p className="text-muted-foreground text-sm">Loading Sentry sources...</p>
        ) : !sources?.length ? (
          <p className="text-muted-foreground text-sm">No Sentry sources configured.</p>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-sm">
              <thead>
                <tr className="border-b text-left text-xs uppercase tracking-wider text-muted-foreground">
                  <th className="pb-2 pr-4 font-medium">Name</th>
                  <th className="pb-2 pr-4 font-medium">Sentry</th>
                  <th className="pb-2 pr-4 font-medium">Target Repo</th>
                  <th className="pb-2 pr-4 font-medium">Labels</th>
                  <th className="pb-2 pr-4 font-medium">Enabled</th>
                  <th className="pb-2 pr-4 font-medium">Last Poll</th>
                  <th className="pb-2 font-medium">Actions</th>
                </tr>
              </thead>
              <tbody>
                {sources.map((s) => (
                  <tr key={s.id} className="border-b border-border/50 hover:bg-secondary/40 transition-colors duration-100">
                    <td className="py-2 pr-4 font-mono">{s.name}</td>
                    <td className="py-2 pr-4 font-mono text-xs">
                      {s.sentry_org}/{s.sentry_projects.length ? s.sentry_projects.join(', ') : '*'}
                      {s.environments.length > 0 && (
                        <span className="text-muted-foreground"> ({s.environments.join(', ')})</span>
                      )}
                    </td>
                    <td className="py-2 pr-4 font-mono">{s.target_repo}</td>
                    <td className="py-2 pr-4">
                      <div className="flex flex-wrap gap-1">
                        {s.labels.map((l) => (
                          <Badge key={l} variant="secondary" className="text-xs">{l}</Badge>
                        ))}
                      </div>
                    </td>
                    <td className="py-2 pr-4">
                      <Badge
                        variant={s.enabled ? 'default' : 'outline'}
                        className="cursor-pointer"
                        onClick={() => toggleMutation.mutate(s.id)}
                      >
                        {s.enabled ? 'On' : 'Off'}
                      </Badge>
                    </td>
                    <td className="py-2 pr-4 text-xs">
                      {s.last_polled_at ? new Date(s.last_polled_at).toLocaleString() : 'Never'}
                      {s.last_error && (
                        <p className="text-destructive max-w-xs truncate" title={s.last_error}>{s.last_error}</p>
                      )}
                    </td>
                    <td className="py-2">
                      <div className="flex gap-1">
                        <Button variant="ghost" size="sm" onClick={() => openEdit(s)} title="Edit">
                          <Pencil className="size-4" />
                        </Button>
                        <Button variant="ghost" size="sm" onClick={() => setTestSourceId(s.id)} title="Test Poll">
                          <FlaskConical className="size-4" />
                        </Button>
                        <Button variant="ghost" size="sm" onClick={() => setIssuesSourceId(s.id)} title="View Issues">
                          <Eye className="size-4" />
                        </Button>
                        <Button
                          variant="ghost"
                          size="sm"
                          onClick={() => setDeleteId(s.id)}
                          className="text-destructive hover:text-destructive"
                          title="Delete"
                        >
                          <Trash2 className="size-4" />
                        </Button>
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}

        <SentrySourceDialog
          mode="create"
          open={showAdd}
          onOpenChange={setShowAdd}
          form={newSource}
          setForm={setNewSource}
          onSubmit={(e) => { e.preventDefault(); createMutation.mutate(sentryFormToInput(newSource)); }}
          mutation={createMutation}
        />

        <SentrySourceDialog
          mode="edit"
          open={editSource !== null}
          onOpenChange={(open) => { if (!open) setEditSource(null); }}
          form={editForm}
          setForm={setEditForm}
          onSubmit={(e) => {
            e.preventDefault();
            if (editSource) updateMutation.mutate({ id: editSource.id, data: sentryFormToInput(editForm) });
          }}
          mutation={updateMutation}
        />

        <Dialog open={deleteId !== null} onOpenChange={(open) => { if (!open) setDeleteId(null); }}>
          <DialogContent>
            <DialogHeader>
              <DialogTitle>Delete Sentry Source</DialogTitle>
              <DialogDescription>
                GitHub issues already opened stay open. This action cannot be undone.
              </DialogDescription>
            </DialogHeader>
            <DialogFooter>
              <Button variant="outline" onClick={() => setDeleteId(null)}>
                Cancel
              </Button>
              <Button
                variant="destructive"
                onClick={() => deleteId !== null && deleteMutation.mutate(deleteId)}
                disabled={deleteMutation.isPending}
              >
                {deleteMutation.isPending ? 'Deleting...' : 'Delete'}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>

        {testSourceId !== null && (
          <SentryTestDialog sourceId={testSourceId} onClose={() => setTestSourceId(null)} />
        )}
        {issuesSourceId !== null && (
          <SentryIssuesDialog sourceId={issuesSourceId} onClose={() => setIssuesSourceId(null)} />
        )}
      </CardContent>
    </Card>
  );
}

function SentryTestDialog({ sourceId, onClose }: { sourceId: number; onClose: () => void }) {
  const testMutation = useMutation({ mutationFn: () => testSentrySource(sourceId) });

  return (
    <Dialog open onOpenChange={(open) => { if (!open) onClose(); }}>
      <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>Test Poll</DialogTitle>
          <DialogDescription>
            Dry run: the Sentry issues that would get a GitHub issue. Nothing is created.
          </DialogDescription>
        </DialogHeader>
        {!testMutation.data && !testMutation.isPending && !testMutation.isError && (
          <Button onClick={() => testMutation.mutate()}>Run Test Poll</Button>
        )}
        {testMutation.isPending && <p className="text-muted-foreground text-sm">Polling...</p>}
        {testMutation.isError && (
          <p className="text-destructive text-sm">{(testMutation.error as Error).message}</p>
        )}
        {testMutation.data && (
          testMutation.data.length === 0 ? (
            <p className="text-muted-foreground text-sm">No new Sentry issues since this source was created.</p>
          ) : (
            <ul className="space-y-2 text-sm">
              {testMutation.data.map((issue) => (
                <li key={issue.url} className="flex items-start gap-2">
                  <Badge variant="secondary" className="text-xs shrink-0">{issue.project}</Badge>
                  <a href={issue.url} target="_blank" rel="noopener noreferrer" className="text-primary underline">
                    {issue.title}
                  </a>
                </li>
              ))}
            </ul>
          )
        )}
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>Close</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function SentryIssuesDialog({ sourceId, onClose }: { sourceId: number; onClose: () => void }) {
  const { data: issues, isLoading } = useQuery({
    queryKey: ['admin-sentry-issues', sourceId],
    queryFn: () => listSentryIssues(sourceId),
  });

  return (
    <Dialog open onOpenChange={(open) => { if (!open) onClose(); }}>
      <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>Opened Issues</DialogTitle>
          <DialogDescription>GitHub issues opened from this Sentry source.</DialogDescription>
        </DialogHeader>
        {isLoading ? (
          <p className="text-muted-foreground text-sm">Loading...</p>
        ) : !issues?.length ? (
          <p className="text-muted-foreground text-sm">No issues opened yet.</p>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-sm">
              <thead>
                <tr className="border-b text-left text-xs uppercase tracking-wider text-muted-foreground">
                  <th className="pb-2 pr-4 font-medium">Sentry</th>
                  <th className="pb-2 pr-4 font-medium">Title</th>
                  <th className="pb-2 pr-4 font-medium">GitHub</th>
                  <th className="pb-2 font-medium">Opened</th>
                </tr>
              </thead>
              <tbody>
                {issues.map((issue) => (
                  <tr key={issue.id} className="border-b border-border/50">
                    <td className="py-2 pr-4 font-mono text-xs">
                      <a href={issue.sentry_url} target="_blank" rel="noopener noreferrer" className="text-primary underline">
                        {issue.sentry_short_id}
                      </a>
                    </td>
                    <td className="py-2 pr-4">{issue.title}</td>
                    <td className="py-2 pr-4">
                      <a href={issue.github_issue_url} target="_blank" rel="noopener noreferrer" className="text-primary underline">
                        #{issue.github_issue_number}
                      </a>
                    </td>
                    <td className="py-2 text-xs">{new Date(issue.created_at).toLocaleDateString()}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>Close</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

// ── Cron jobs ──

interface CronFormState {
  name: string;
  schedule: string;
  prompt: string;
  target_repo: string;
  target_base_branch: string;
  run_as_user: string;
  agent_source_id: string;
  shared_prs: boolean;
}

const INITIAL_CRON_FORM: CronFormState = {
  name: '',
  schedule: '0 9 * * 1-5',
  prompt: '',
  target_repo: '',
  target_base_branch: 'main',
  run_as_user: '',
  agent_source_id: '',
  shared_prs: false,
};

function cronFormToInput(form: CronFormState): CronJobInput {
  return {
    name: form.name.trim(),
    schedule: form.schedule.trim(),
    prompt: form.prompt,
    target_repo: form.target_repo.trim(),
    target_base_branch: form.target_base_branch.trim() || 'main',
    run_as_user: form.run_as_user.trim(),
    agent_source_id: form.agent_source_id ? Number(form.agent_source_id) : null,
    shared_prs: form.shared_prs,
  };
}

function CronJobDialog({
  mode,
  open,
  onOpenChange,
  form,
  setForm,
  onSubmit,
  mutation,
}: {
  mode: 'create' | 'edit';
  open: boolean;
  onOpenChange: (open: boolean) => void;
  form: CronFormState;
  setForm: React.Dispatch<React.SetStateAction<CronFormState>>;
  onSubmit: (e: React.FormEvent) => void;
  mutation: { isPending: boolean; isError: boolean; error: Error | null };
}) {
  const isCreate = mode === 'create';
  const { data: agentSources } = useQuery({ queryKey: ['agent-sources'], queryFn: listAgentSources, enabled: open });
  const field = (key: Exclude<keyof CronFormState, 'shared_prs'>) => ({
    value: form[key],
    onChange: (e: React.ChangeEvent<HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement>) =>
      setForm((s) => ({ ...s, [key]: e.target.value })),
  });
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>{isCreate ? 'Add Cron Job' : 'Edit Cron Job'}</DialogTitle>
          <DialogDescription>
            On each tick, a task runs this prompt in a fresh checkout of the repo and opens a PR with what it
            changed. A tick is skipped while the job's previous run is still going.
          </DialogDescription>
        </DialogHeader>
        <form onSubmit={onSubmit} className="space-y-4">
          <div className="space-y-2">
            <Label htmlFor="cron-name">Name</Label>
            <Input id="cron-name" placeholder="Fix conflicting PRs" required {...field('name')} />
          </div>
          <div className="space-y-2">
            <Label htmlFor="cron-schedule">Schedule (cron, UTC)</Label>
            <Input id="cron-schedule" className="font-mono" placeholder="0 9 * * 1-5" required {...field('schedule')} />
            <p className="text-xs text-muted-foreground">
              Minute, hour, day of month, month, day of week. <code>*/30 * * * *</code> is every 30 minutes,{' '}
              <code>0 9 * * 1-5</code> is 09:00 UTC on weekdays.
            </p>
          </div>
          <div className="space-y-2">
            <Label htmlFor="cron-prompt">Prompt</Label>
            <Textarea id="cron-prompt" rows={6} required {...field('prompt')} />
          </div>
          <div className="space-y-2">
            <Label htmlFor="cron-repo">Target Repo</Label>
            <Input id="cron-repo" placeholder="owner/repo" required {...field('target_repo')} />
          </div>
          <div className="space-y-2">
            <Label htmlFor="cron-branch">Base Branch</Label>
            <Input id="cron-branch" placeholder="main" {...field('target_base_branch')} />
          </div>
          <div className="space-y-2">
            <Label htmlFor="cron-user">Run As User</Label>
            <Input id="cron-user" placeholder="username" required {...field('run_as_user')} />
            <p className="text-xs text-muted-foreground">The task is created as this user and runs on the global AI key.</p>
          </div>
          <div className="space-y-2">
            <Label htmlFor="cron-agent-source">Agent source</Label>
            <select id="cron-agent-source" className={SELECT_CLASS} {...field('agent_source_id')}>
              <option value="">Default: Claude Code on the global key</option>
              {agentSources?.map((a) => (
                <option key={a.id} value={String(a.id)}>{a.name}</option>
              ))}
            </select>
          </div>
          <div className="space-y-2">
            <div className="flex items-center gap-2">
              <input
                id="cron-shared-prs"
                type="checkbox"
                className="size-4 accent-primary"
                checked={form.shared_prs}
                onChange={(e) => setForm((s) => ({ ...s, shared_prs: e.target.checked }))}
              />
              <Label htmlFor="cron-shared-prs">Let runs update this job's open PRs</Label>
            </div>
            <p className="text-xs text-muted-foreground">
              Each run gets the open PRs that Tekton opened for this job's earlier runs, with their reviews and
              conflicts, and can push commits to them instead of opening a new one. Reviews and comments from people
              who can't push to the repo are left out.
            </p>
          </div>
          <DialogFooter>
            <Button type="button" variant="outline" onClick={() => onOpenChange(false)}>
              Cancel
            </Button>
            <Button type="submit" disabled={mutation.isPending}>
              {mutation.isPending
                ? (isCreate ? 'Creating...' : 'Saving...')
                : (isCreate ? 'Create Job' : 'Save Changes')}
            </Button>
          </DialogFooter>
          {mutation.isError && (
            <p className="text-destructive text-sm">{(mutation.error as Error).message}</p>
          )}
        </form>
      </DialogContent>
    </Dialog>
  );
}

function CronJobsSection({ queryClient }: { queryClient: ReturnType<typeof useQueryClient> }) {
  const { data: me } = useQuery({ queryKey: ['me'], queryFn: getMe });
  const [showAdd, setShowAdd] = useState(false);
  const [newJob, setNewJob] = useState<CronFormState>({ ...INITIAL_CRON_FORM });
  const [editJob, setEditJob] = useState<CronJob | null>(null);
  const [editForm, setEditForm] = useState<CronFormState>({ ...INITIAL_CRON_FORM });
  const [deleteId, setDeleteId] = useState<number | null>(null);
  const [runsJobId, setRunsJobId] = useState<number | null>(null);
  const [runNotice, setRunNotice] = useState<{ jobId: number; text: string; error: boolean } | null>(null);

  const { data: jobs, isLoading } = useQuery({
    queryKey: ['admin-cron-jobs'],
    queryFn: listCronJobs,
    refetchInterval: 15000,
  });
  const invalidate = () => {
    queryClient.invalidateQueries({ queryKey: ['admin-cron-jobs'] });
    queryClient.invalidateQueries({ queryKey: ['admin-cron-runs'] });
  };

  const createMutation = useMutation({
    mutationFn: createCronJob,
    onSuccess: () => {
      invalidate();
      setShowAdd(false);
    },
  });
  const updateMutation = useMutation({
    mutationFn: ({ id, data }: { id: number; data: CronJobInput }) => updateCronJob(id, data),
    onSuccess: () => {
      invalidate();
      setEditJob(null);
    },
  });
  const deleteMutation = useMutation({
    mutationFn: deleteCronJob,
    onSuccess: () => {
      invalidate();
      setDeleteId(null);
    },
  });
  const toggleMutation = useMutation({ mutationFn: toggleCronJob, onSuccess: invalidate });
  const runMutation = useMutation({
    mutationFn: runCronJob,
    onSuccess: (result, jobId) => {
      invalidate();
      const text =
        result.outcome === 'started'
          ? 'Run started.'
          : result.outcome === 'skipped'
            ? 'Skipped: the previous run is still going.'
            : `Could not start a run: ${result.message ?? 'unknown error'}`;
      setRunNotice({ jobId, text, error: result.outcome === 'failed' });
    },
    onError: (e, jobId) => setRunNotice({ jobId, text: (e as Error).message, error: true }),
  });

  const openEdit = (j: CronJob) => {
    setEditJob(j);
    setEditForm({
      name: j.name,
      schedule: j.schedule,
      prompt: j.prompt,
      target_repo: j.target_repo,
      target_base_branch: j.target_base_branch,
      run_as_user: j.run_as_user,
      agent_source_id: j.agent_source_id === null ? '' : String(j.agent_source_id),
      shared_prs: j.shared_prs,
    });
  };

  return (
    <Card>
      <CardHeader>
        <div className="flex items-center justify-between">
          <CardTitle className="flex items-center gap-2">
            <Clock className="size-5" />
            Cron Jobs
          </CardTitle>
          <Button size="sm" onClick={() => { setNewJob({ ...INITIAL_CRON_FORM, run_as_user: me?.login ?? '' }); setShowAdd(true); }}>
            <Plus className="size-4 mr-1" />
            Add Cron Job
          </Button>
        </div>
      </CardHeader>
      <CardContent>
        {isLoading ? (
          <p className="text-muted-foreground text-sm">Loading cron jobs...</p>
        ) : !jobs?.length ? (
          <p className="text-muted-foreground text-sm">No cron jobs configured.</p>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-sm">
              <thead>
                <tr className="border-b text-left text-xs uppercase tracking-wider text-muted-foreground">
                  <th className="pb-2 pr-4 font-medium">Name</th>
                  <th className="pb-2 pr-4 font-medium">Schedule (UTC)</th>
                  <th className="pb-2 pr-4 font-medium">Target Repo</th>
                  <th className="pb-2 pr-4 font-medium">Enabled</th>
                  <th className="pb-2 pr-4 font-medium">Next Run</th>
                  <th className="pb-2 pr-4 font-medium">Running</th>
                  <th className="pb-2 font-medium">Actions</th>
                </tr>
              </thead>
              <tbody>
                {jobs.map((j) => (
                  <tr key={j.id} className="border-b border-border/50 hover:bg-secondary/40 transition-colors duration-100">
                    <td className="py-2 pr-4 font-mono">
                      {j.name}
                      {j.shared_prs && (
                        <Badge variant="outline" className="ml-2 font-sans" title="Runs can update this job's open PRs">
                          Updates PRs
                        </Badge>
                      )}
                      {runNotice?.jobId === j.id && (
                        <p className={`text-xs font-sans ${runNotice.error ? 'text-destructive' : 'text-muted-foreground'}`}>
                          {runNotice.text}
                        </p>
                      )}
                    </td>
                    <td className="py-2 pr-4 font-mono text-xs">{j.schedule}</td>
                    <td className="py-2 pr-4 font-mono">
                      {j.target_repo}
                      <span className="text-muted-foreground"> ({j.target_base_branch})</span>
                    </td>
                    <td className="py-2 pr-4">
                      <Badge
                        variant={j.enabled ? 'default' : 'outline'}
                        className="cursor-pointer"
                        onClick={() => toggleMutation.mutate(j.id)}
                      >
                        {j.enabled ? 'On' : 'Off'}
                      </Badge>
                    </td>
                    <td className="py-2 pr-4 text-xs">
                      {j.next_run_at ? new Date(j.next_run_at).toLocaleString() : '—'}
                    </td>
                    <td className="py-2 pr-4 text-xs">
                      {j.active_task_id ? (
                        <Link to={`/tasks/${j.active_task_id}`} className="text-primary underline font-mono">
                          {j.active_task_id.slice(0, 6)}
                        </Link>
                      ) : (
                        <span className="text-muted-foreground">Idle</span>
                      )}
                    </td>
                    <td className="py-2">
                      <div className="flex gap-1">
                        <Button
                          variant="ghost"
                          size="sm"
                          onClick={() => runMutation.mutate(j.id)}
                          disabled={runMutation.isPending}
                          title="Run now"
                        >
                          <Play className="size-4" />
                        </Button>
                        <Button variant="ghost" size="sm" onClick={() => setRunsJobId(j.id)} title="Run history">
                          <History className="size-4" />
                        </Button>
                        <Button variant="ghost" size="sm" onClick={() => openEdit(j)} title="Edit">
                          <Pencil className="size-4" />
                        </Button>
                        <Button
                          variant="ghost"
                          size="sm"
                          onClick={() => setDeleteId(j.id)}
                          className="text-destructive hover:text-destructive"
                          title="Delete"
                        >
                          <Trash2 className="size-4" />
                        </Button>
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}

        <CronJobDialog
          mode="create"
          open={showAdd}
          onOpenChange={setShowAdd}
          form={newJob}
          setForm={setNewJob}
          onSubmit={(e) => { e.preventDefault(); createMutation.mutate(cronFormToInput(newJob)); }}
          mutation={createMutation}
        />

        <CronJobDialog
          mode="edit"
          open={editJob !== null}
          onOpenChange={(open) => { if (!open) setEditJob(null); }}
          form={editForm}
          setForm={setEditForm}
          onSubmit={(e) => {
            e.preventDefault();
            if (editJob) updateMutation.mutate({ id: editJob.id, data: cronFormToInput(editForm) });
          }}
          mutation={updateMutation}
        />

        <Dialog open={deleteId !== null} onOpenChange={(open) => { if (!open) setDeleteId(null); }}>
          <DialogContent>
            <DialogHeader>
              <DialogTitle>Delete Cron Job</DialogTitle>
              <DialogDescription>
                No more runs will start. A run already going finishes on its own. This action cannot be undone.
              </DialogDescription>
            </DialogHeader>
            <DialogFooter>
              <Button variant="outline" onClick={() => setDeleteId(null)}>
                Cancel
              </Button>
              <Button
                variant="destructive"
                onClick={() => deleteId !== null && deleteMutation.mutate(deleteId)}
                disabled={deleteMutation.isPending}
              >
                {deleteMutation.isPending ? 'Deleting...' : 'Delete'}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>

        {runsJobId !== null && <CronRunsDialog jobId={runsJobId} onClose={() => setRunsJobId(null)} />}
      </CardContent>
    </Card>
  );
}

function CronRunsDialog({ jobId, onClose }: { jobId: number; onClose: () => void }) {
  const { data: runs, isLoading } = useQuery({
    queryKey: ['admin-cron-runs', jobId],
    queryFn: () => listCronJobRuns(jobId),
  });
  return (
    <Dialog open onOpenChange={(open) => { if (!open) onClose(); }}>
      <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>Run History</DialogTitle>
          <DialogDescription>Each tick and Run now, newest first.</DialogDescription>
        </DialogHeader>
        {isLoading ? (
          <p className="text-muted-foreground text-sm">Loading runs...</p>
        ) : !runs?.length ? (
          <p className="text-muted-foreground text-sm">No runs yet.</p>
        ) : (
          <table className="w-full text-sm">
            <thead>
              <tr className="border-b text-left text-xs uppercase tracking-wider text-muted-foreground">
                <th className="pb-2 pr-4 font-medium">When</th>
                <th className="pb-2 pr-4 font-medium">Trigger</th>
                <th className="pb-2 pr-4 font-medium">Outcome</th>
                <th className="pb-2 pr-4 font-medium">Task</th>
                <th className="pb-2 font-medium">PR</th>
              </tr>
            </thead>
            <tbody>
              {runs.map((r) => (
                <tr key={r.id} className="border-b border-border/50">
                  <td className="py-2 pr-4 text-xs whitespace-nowrap">{r.created_at}</td>
                  <td className="py-2 pr-4 text-xs">{r.trigger === 'manual' ? 'Run now' : 'Schedule'}</td>
                  <td className="py-2 pr-4">
                    <Badge
                      variant={r.outcome === 'started' ? 'default' : r.outcome === 'failed' ? 'destructive' : 'secondary'}
                      className="text-xs"
                    >
                      {r.outcome}
                    </Badge>
                    {r.message && (
                      <p className="text-xs text-muted-foreground max-w-xs truncate" title={r.message}>{r.message}</p>
                    )}
                  </td>
                  <td className="py-2 pr-4 text-xs">
                    {r.task_id ? (
                      <Link to={`/tasks/${r.task_id}`} className="text-primary underline">
                        {r.task_name ?? r.task_id.slice(0, 6)}
                      </Link>
                    ) : '-'}
                    {r.outcome === 'started' && r.task_status && (
                      <span className="text-muted-foreground"> ({r.task_status})</span>
                    )}
                  </td>
                  <td className="py-2 text-xs">
                    {r.pr_url ? (
                      <a href={r.pr_url} target="_blank" rel="noopener noreferrer" className="text-primary underline">
                        PR
                      </a>
                    ) : '-'}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </DialogContent>
    </Dialog>
  );
}
