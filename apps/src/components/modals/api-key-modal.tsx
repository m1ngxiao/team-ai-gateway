"use client";

import { useEffect, useMemo, useState } from "react";
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogFooter,
} from "@/components/ui/dialog";
import { Button, buttonVariants } from "@/components/ui/button";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { useRuntimeCapabilities } from "@/hooks/useRuntimeCapabilities";
import { accountClient } from "@/lib/api/account-client";
import {
  buildAggregateApiListQueryKey,
  buildAccountListQueryKey,
  buildManagedModelSelectorQueryKey,
} from "@/lib/api/account-query-keys";
import {
  managedModelsV2Client,
  managedModelV2ToModelInfo,
} from "@/lib/api/managed-models-v2";
import { appClient } from "@/lib/api/app-client";
import {
  isActiveClaudeAggregateApi,
  isActiveOpenAiAggregateApi,
} from "@/lib/aggregate-api-provider";
import { CODEX_PROFILE_CANDIDATES_QUERY_KEY } from "@/lib/api/codex-profile-client";
import { useAppStore } from "@/lib/store/useAppStore";
import { useI18n } from "@/lib/i18n/provider";
import { copyTextToClipboard } from "@/lib/utils/clipboard";
import { findBestMatchingModel } from "@/lib/api/model-catalog";
import {
  type QuotaLimitUnit,
  estimateQuotaLimitUsd,
  formatQuotaLimitUsd,
  formatQuotaLimitValue,
  parseQuotaLimitTokens,
  resolveQuotaLimitUnit,
  sanitizeQuotaLimitValue,
  QUOTA_LIMIT_REFERENCE_PRICE_USD_PER_1K_TOKENS,
} from "@/lib/utils/api-key-quota";
import { toast } from "sonner";
import { useQueryClient, useQuery } from "@tanstack/react-query";
import { Key, Clipboard, ShieldCheck, Info } from "lucide-react";
import type { ApiKey, ApiKeyOwner, ApiKeyUpstreamProvider, AppUser } from "@/types";

const PROTOCOL_LABELS: Record<string, string> = {
  openai_compat: "通配兼容 (Codex / Claude Code / Gemini CLI)",
  anthropic_native: "通配兼容 (Codex / Claude Code / Gemini CLI)",
  gemini_native: "通配兼容 (Codex / Claude Code / Gemini CLI)",
};

const REASONING_LABELS: Record<string, string> = {
  auto: "跟随请求",
  low: "低 (low)",
  medium: "中 (medium)",
  high: "高 (high)",
  xhigh: "极高 (xhigh)",
  max: "最大 (max)",
};

const SERVICE_TIER_LABELS: Record<string, string> = {
  auto: "跟随请求",
  default: "标准 (Standard)",
  fast: "快速 (Fast)",
  ultrafast: "超快 (Ultrafast)",
  flex: "弹性 (Flex)",
};

function normalizeEditableServiceTier(value?: string | null): string {
  const normalized = String(value || "").trim().toLowerCase();
  if (normalized === "standard") return "default";
  if (normalized === "priority") return "fast";
  return ["default", "fast", "ultrafast", "flex"].includes(normalized)
    ? normalized
    : "";
}

const ROTATION_STRATEGY_LABELS: Record<string, string> = {
  account_rotation: "账号轮转",
  aggregate_api_rotation: "聚合API轮转",
  hybrid_rotation: "混合轮转（账号优先）",
  hybrid_aggregate_first_rotation: "混合轮转（聚合优先）",
};

const ACCOUNT_PLAN_FILTER_LABELS: Record<string, string> = {
  all: "全部账号",
  free: "Free",
  go: "Go",
  plus: "Plus",
  pro: "Pro",
  team: "Team",
  business: "Business",
  enterprise: "Enterprise",
  edu: "Edu",
  unknown: "未知计划",
};

const ALL_ACCOUNT_GROUPS_VALUE = "__all_account_groups__";

function accountGroupOptionValue(groupName: string): string {
  return `group:${groupName}`;
}

function accountGroupNameFromOption(value: string): string {
  return value.startsWith("group:") ? value.slice("group:".length) : "";
}

interface ApiKeyModalProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  apiKey?: ApiKey | null;
  appUsers?: AppUser[];
  apiKeyOwner?: ApiKeyOwner | null;
  distributionEnabled?: boolean;
  isAdminMode?: boolean;
  showMemberOwnership?: boolean;
  onOwnerSaved?: () => Promise<void> | void;
}

function userCanOwnApiKey(user: AppUser): boolean {
  return user.role !== "admin";
}

function appUserLabel(user: AppUser | null | undefined): string {
  if (!user) return "选择可分发成员";
  return user.displayName ? `${user.displayName} (${user.username})` : user.username;
}

/**
 * 函数 `ApiKeyModal`
 *
 * 作者: gaohongshun
 *
 * 时间: 2026-04-02
 *
 * # 参数
 * - params: 参数 params
 *
 * # 返回
 * 返回函数执行结果
 */
export function ApiKeyModal({
  open,
  onOpenChange,
  apiKey,
  appUsers = [],
  apiKeyOwner,
  distributionEnabled = false,
  isAdminMode = true,
  showMemberOwnership = isAdminMode,
  onOwnerSaved,
}: ApiKeyModalProps) {
  const { t } = useI18n();
  const serviceStatus = useAppStore((state) => state.serviceStatus);
  const { canAccessManagementRpc } = useRuntimeCapabilities();
  const [name, setName] = useState("");
  const [protocolType, setProtocolType] = useState("openai_compat");
  const [modelSlug, setModelSlug] = useState("");
  const [reasoningEffort, setReasoningEffort] = useState("");
  const [serviceTier, setServiceTier] = useState("");
  const [rotationStrategy, setRotationStrategy] = useState("account_rotation");
  const [upstreamProvider, setUpstreamProvider] = useState<ApiKeyUpstreamProvider | "">("");
  const [aggregateApiId, setAggregateApiId] = useState("");
  const [accountPlanFilter, setAccountPlanFilter] = useState("all");
  const [accountGroupFilter, setAccountGroupFilter] = useState("");
  const [weeklyLimitMode, setWeeklyLimitMode] = useState<
    "default" | "unlimited" | "custom"
  >("default");
  const [weeklyLimitUsdValue, setWeeklyLimitUsdValue] = useState("");
  const [quotaLimitValue, setQuotaLimitValue] = useState("");
  const [quotaLimitUnit, setQuotaLimitUnit] = useState<QuotaLimitUnit>("k");
  const [upstreamBaseUrl, setUpstreamBaseUrl] = useState("");
  const [customKey, setCustomKey] = useState("");
  const [ownerUserId, setOwnerUserId] = useState("");
  const [generatedKey, setGeneratedKey] = useState("");

  const [isLoading, setIsLoading] = useState(false);
  const queryClient = useQueryClient();
  const isServiceReady = canAccessManagementRpc && serviceStatus.connected;
  const memberOwnershipEnabled = isAdminMode && showMemberOwnership;
  const claudeUsesAggregate = upstreamProvider === "claude" && rotationStrategy === "aggregate_api_rotation";
  const claudeUsesSubscription = upstreamProvider === "claude" && rotationStrategy === "account_rotation";
  const protocolLabel = claudeUsesSubscription
    ? "Claude 订阅账号池（Messages / Responses）"
    : claudeUsesAggregate
      ? "Claude API 聚合（依上游能力）"
      : PROTOCOL_LABELS[protocolType] || "通配兼容 (Codex / Claude Code / Gemini CLI)";
  const usesAccountPlanFilter =
    upstreamProvider !== "claude" &&
    (rotationStrategy === "account_rotation" ||
      rotationStrategy === "hybrid_rotation" ||
      rotationStrategy === "hybrid_aggregate_first_rotation");
  const billableUsers = useMemo(
    () => appUsers.filter((user) => userCanOwnApiKey(user)),
    [appUsers],
  );
  const billableUsersById = useMemo(
    () => new Map(billableUsers.map((user) => [user.id, user])),
    [billableUsers],
  );
  const unavailableMessage = canAccessManagementRpc
    ? t("服务未连接，平台密钥与模型配置暂不可编辑；连接恢复后可继续操作。")
    : t("当前运行环境暂不支持平台密钥管理。");

  const { data: models } = useQuery({
    queryKey: buildManagedModelSelectorQueryKey(serviceStatus.addr),
    queryFn: async () => {
      const result = await managedModelsV2Client.list(false, serviceStatus.addr);
      return { models: result.items.map(managedModelV2ToModelInfo) };
    },
    enabled: open && isServiceReady,
  });

  const { data: aggregateApis = [] } = useQuery({
    queryKey: buildAggregateApiListQueryKey(serviceStatus.addr),
    queryFn: () => accountClient.listAggregateApis(serviceStatus.addr),
    enabled: open && isAdminMode && isServiceReady,
    retry: 1,
  });

  const claudeUpstreams = useMemo(
    () => aggregateApis.filter((api) => isActiveClaudeAggregateApi(api.providerType, api.status)),
    [aggregateApis],
  );
  const activeClaudeAggregateIds = useMemo(
    () => new Set(claudeUpstreams.map((api) => api.id)),
    [claudeUpstreams],
  );

  const activeOpenAiAggregateIds = useMemo(
    () =>
      new Set(
        aggregateApis
          .filter((api) =>
            isActiveOpenAiAggregateApi(api.providerType, api.status, protocolType),
          )
          .map((api) => api.id),
      ),
    [aggregateApis, protocolType],
  );

  const { data: accountList } = useQuery({
    queryKey: buildAccountListQueryKey(serviceStatus.addr),
    queryFn: () => accountClient.list(serviceStatus.addr),
    enabled: open && isAdminMode && isServiceReady,
    retry: 1,
  });

  const accountGroupOptions = useMemo(() => {
    const groups = new Set<string>();
    for (const account of accountList?.items || []) {
      const groupName = String(account.groupName || "").trim();
      if (groupName) groups.add(groupName);
    }
    const selectedGroup = accountGroupFilter.trim();
    if (selectedGroup) groups.add(selectedGroup);
    return Array.from(groups).sort((left, right) =>
      left.localeCompare(right, undefined, { numeric: true, sensitivity: "base" }),
    );
  }, [accountGroupFilter, accountList?.items]);

  const memberClaudeModelIsReadOnly = !isAdminMode && upstreamProvider === "claude";
  const providerModels = useMemo(
    () =>
      (models?.models || []).filter((model) => {
        if (upstreamProvider === "claude") {
          return (
            isAdminMode &&
            Boolean(
              model.routes?.some(
                (route) =>
                  (claudeUsesAggregate
                    ? route.sourceKind === "aggregate_api" && activeClaudeAggregateIds.has(route.sourceId)
                    : route.sourceKind === "account_pool" && route.sourceId === "claude") &&
                  route.enabled,
              ),
            )
          );
        }
        if (upstreamProvider !== "openai") return false;
        if (!isAdminMode) {
          const provider = String(model.provider || "").trim().toLowerCase();
          return provider !== "claude" && provider !== "anthropic";
        }
        const includeAccountPool = rotationStrategy !== "aggregate_api_rotation";
        const includeAggregateApi = rotationStrategy !== "account_rotation";
        return Boolean(
          model.routes?.some(
            (route) =>
              route.enabled &&
              ((includeAccountPool &&
                route.sourceKind === "account_pool" &&
                route.sourceId === "default") ||
                (includeAggregateApi &&
                  route.sourceKind === "aggregate_api" &&
                  activeOpenAiAggregateIds.has(route.sourceId))),
          ),
        );
      }),
    [
      activeOpenAiAggregateIds,
      activeClaudeAggregateIds,
      claudeUsesAggregate,
      isAdminMode,
      models?.models,
      rotationStrategy,
      upstreamProvider,
    ],
  );
  const selectedModelInfo = useMemo(
    () => findBestMatchingModel(providerModels, modelSlug),
    [modelSlug, providerModels],
  );

  const visibleModels = useMemo(() => {
    const catalog = providerModels;
    const selectedSlug = String(modelSlug || "").trim();
    const baseModels = catalog.filter((model) => {
      if (model.supportedInApi && model.supportsTextGeneration !== false) {
        return true;
      }
      return Boolean(selectedSlug) && model.slug === selectedModelInfo?.slug;
    });
    if (selectedModelInfo && selectedModelInfo.slug !== selectedSlug) {
      return [
        {
          ...selectedModelInfo,
          slug: selectedSlug,
          displayName: selectedModelInfo.displayName || selectedSlug,
        },
        ...baseModels,
      ];
    }
    return baseModels;
  }, [modelSlug, providerModels, selectedModelInfo]);

  const modelLabelMap = Object.fromEntries(
    visibleModels.map((model) => [model.slug, model.displayName || model.slug]),
  );

  const quotaLimitTokenPreview = useMemo(
    () => parseQuotaLimitTokens(quotaLimitValue, quotaLimitUnit),
    [quotaLimitUnit, quotaLimitValue],
  );
  const quotaLimitUsdPreview = estimateQuotaLimitUsd(quotaLimitTokenPreview);

  useEffect(() => {
    if (!open) return;

    if (!apiKey) {
      setName("");
      setProtocolType("openai_compat");
      setModelSlug("");
      setReasoningEffort("");
      setServiceTier("");
      setRotationStrategy("account_rotation");
      setUpstreamProvider(isAdminMode ? "" : "openai");
      setAggregateApiId("");
      setAccountPlanFilter("all");
      setAccountGroupFilter("");
      setWeeklyLimitMode("default");
      setWeeklyLimitUsdValue("");
      setQuotaLimitValue("");
      setQuotaLimitUnit("k");
      setUpstreamBaseUrl("");
      setCustomKey("");
      setOwnerUserId(
        memberOwnershipEnabled && distributionEnabled ? billableUsers[0]?.id || "" : "",
      );
      setGeneratedKey("");
      return;
    }

    setName(apiKey.name || "");
    setProtocolType(apiKey.protocol || "openai_compat");
    setModelSlug(apiKey.modelSlug || "");
    setReasoningEffort(apiKey.reasoningEffort || "");
    setServiceTier(normalizeEditableServiceTier(apiKey.serviceTier));
    setRotationStrategy(apiKey.rotationStrategy || "account_rotation");
    setUpstreamProvider(isAdminMode && apiKey.requiresRouteReview ? "" : apiKey.upstreamProvider || "openai");
    setAggregateApiId(apiKey.aggregateApiId || "");
    setAccountPlanFilter(apiKey.accountPlanFilter || "all");
    setAccountGroupFilter(apiKey.accountGroupFilter || "");
    if (
      typeof apiKey.weeklyLimitCents === "number" &&
      Number.isFinite(apiKey.weeklyLimitCents)
    ) {
      if (apiKey.weeklyLimitCents <= 0) {
        setWeeklyLimitMode("unlimited");
        setWeeklyLimitUsdValue("");
      } else {
        setWeeklyLimitMode("custom");
        setWeeklyLimitUsdValue(
          String(Number((apiKey.weeklyLimitCents / 100).toFixed(2))),
        );
      }
    } else {
      setWeeklyLimitMode("default");
      setWeeklyLimitUsdValue("");
    }
    const resolvedQuotaUnit = resolveQuotaLimitUnit(apiKey.quotaLimitTokens);
    setQuotaLimitUnit(resolvedQuotaUnit);
    setQuotaLimitValue(
      formatQuotaLimitValue(apiKey.quotaLimitTokens, resolvedQuotaUnit),
    );
    setGeneratedKey("");
    setCustomKey("");
    setUpstreamBaseUrl(apiKey.upstreamBaseUrl || "");
    setOwnerUserId(
      memberOwnershipEnabled && apiKeyOwner?.ownerKind === "user"
        ? apiKeyOwner.ownerUserId || ""
        : "",
    );
  }, [
    apiKey,
    apiKeyOwner,
    billableUsers,
    distributionEnabled,
    isAdminMode,
    memberOwnershipEnabled,
    open,
  ]);

  const handleUpstreamProviderChange = (value: string | null) => {
    if (!isAdminMode || (value !== "openai" && value !== "claude")) return;
    if (value === upstreamProvider) return;
    setUpstreamProvider(value);
    if (value === "claude") setProtocolType("openai_compat");
    setAggregateApiId("");
    setRotationStrategy("account_rotation");
    setModelSlug("");
    setReasoningEffort("");
    setServiceTier("");
    setAccountPlanFilter("all");
    setAccountGroupFilter("");
    setUpstreamBaseUrl("");
  };

  const handleQuotaLimitUnitChange = (unit: QuotaLimitUnit) => {
    const currentTokens = parseQuotaLimitTokens(quotaLimitValue, quotaLimitUnit);
    setQuotaLimitUnit(unit);
    if (currentTokens !== null) {
      setQuotaLimitValue(formatQuotaLimitValue(currentTokens, unit));
    }
  };

  /**
   * 函数 `handleSave`
   *
   * 作者: gaohongshun
   *
   * 时间: 2026-04-02
   *
   * # 参数
   * 无
   *
   * # 返回
   * 返回函数执行结果
   */
  const handleSave = async () => {
    if (!isServiceReady) {
      toast.info(
        canAccessManagementRpc
          ? t("服务未连接，暂时无法保存平台密钥")
          : t("当前运行环境暂不支持平台密钥管理"),
      );
      return;
    }
    setIsLoading(true);
    try {
      const normalizedOwnerUserId =
        memberOwnershipEnabled && ownerUserId && ownerUserId !== "__none__"
          ? ownerUserId
          : "";
      if (memberOwnershipEnabled && distributionEnabled && !normalizedOwnerUserId) {
        throw new Error(t("请选择平台 Key 归属成员"));
      }
      if (isAdminMode && !upstreamProvider) {
        throw new Error(t("请选择上游池"));
      }
      if (
        isAdminMode &&
        upstreamProvider === "claude" &&
        !["account_rotation", "aggregate_api_rotation"].includes(rotationStrategy)
      ) {
        throw new Error(t("Claude 上游仅支持账号轮转或聚合 API 轮转"));
      }
      if (
        isAdminMode && claudeUsesAggregate &&
        !claudeUpstreams.some((api) => api.id === aggregateApiId)
      ) {
        throw new Error(t("请选择可用的 Claude API 上游"));
      }
      if (
        isAdminMode &&
        upstreamProvider === "claude" &&
        modelSlug &&
        modelSlug !== "auto" &&
        !findBestMatchingModel(providerModels, modelSlug)
      ) {
        throw new Error(t(claudeUsesAggregate ? "绑定模型没有可用的 Claude API 路由" : "绑定模型没有可用的 Claude 账号路由"));
      }
      let resolvedWeeklyLimitCents: number | null = null;
      if (isAdminMode) {
        if (weeklyLimitMode === "unlimited") {
          resolvedWeeklyLimitCents = 0;
        } else if (weeklyLimitMode === "custom") {
          const parsedUsd = Number(weeklyLimitUsdValue.trim());
          if (!Number.isFinite(parsedUsd) || parsedUsd <= 0) {
            throw new Error(t("自定义周上限必须是大于 0 的美元金额"));
          }
          resolvedWeeklyLimitCents = Math.max(1, Math.round(parsedUsd * 100));
        } else {
          resolvedWeeklyLimitCents = null;
        }
      }
      const params = {
        name: name || null,
        ...(!memberClaudeModelIsReadOnly
          ? {
              modelSlug: !modelSlug || modelSlug === "auto" ? null : modelSlug,
              reasoningEffort:
                !reasoningEffort || reasoningEffort === "auto"
                  ? null
                  : reasoningEffort,
              serviceTier:
                !serviceTier || serviceTier === "auto" ? null : serviceTier,
            }
          : {}),
        protocolType,
        upstreamBaseUrl: upstreamBaseUrl || null,
        staticHeadersJson: null,
        ...(isAdminMode
          ? {
              rotationStrategy,
              upstreamProvider: upstreamProvider as ApiKeyUpstreamProvider,
              ...(apiKey?.requiresRouteReview ? { confirmRouteReview: true } : {}),
              aggregateApiId: aggregateApiId || null,
              accountPlanFilter:
                usesAccountPlanFilter && accountPlanFilter !== "all"
                  ? accountPlanFilter
                  : null,
              accountGroupFilter:
                usesAccountPlanFilter && accountGroupFilter.trim()
                  ? accountGroupFilter.trim()
                  : null,
              weeklyLimitCents: resolvedWeeklyLimitCents,
            }
          : {}),
        quotaLimitTokens: quotaLimitTokenPreview,
        customKey: !apiKey?.id && customKey.trim() ? customKey.trim() : null,
      };

      let savedKeyId = apiKey?.id || "";
      if (apiKey?.id) {
        await accountClient.updateApiKey(apiKey.id, params, serviceStatus.addr);
        savedKeyId = apiKey.id;
        toast.success(t("密钥配置已更新"));
      } else {
        const result = await accountClient.createApiKey(
          params,
          serviceStatus.addr,
        );
        savedKeyId = result.id;
        setGeneratedKey(result.key);
        toast.success(t("平台密钥已创建"));
      }
      if (memberOwnershipEnabled && savedKeyId && normalizedOwnerUserId) {
        await appClient.setApiKeyOwner(
          {
            keyId: savedKeyId,
            ownerKind: "user",
            ownerUserId: normalizedOwnerUserId,
            projectId: null,
          },
          serviceStatus.addr,
        );
        await onOwnerSaved?.();
      }

      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ["apikeys"] }),
        queryClient.invalidateQueries({ queryKey: ["managed-models-v2"] }),
        queryClient.invalidateQueries({
          queryKey: ["account-manager", "api-key-owners"],
        }),
        queryClient.invalidateQueries({ queryKey: ["startup-snapshot"] }),
        queryClient.invalidateQueries({ queryKey: ["dashboard", "member-summary"] }),
        queryClient.invalidateQueries({ queryKey: CODEX_PROFILE_CANDIDATES_QUERY_KEY }),
      ]);
      onOpenChange(false);
    } catch (err: unknown) {
      toast.error(
        `操作失败: ${err instanceof Error ? err.message : String(err)}`,
      );
    } finally {
      setIsLoading(false);
    }
  };

  /**
   * 函数 `copyKey`
   *
   * 作者: gaohongshun
   *
   * 时间: 2026-04-02
   *
   * # 参数
   * 无
   *
   * # 返回
   * 返回函数执行结果
   */
  const copyKey = async () => {
    try {
      await copyTextToClipboard(generatedKey);
      toast.success(t("密钥已复制"));
    } catch (error: unknown) {
      toast.error(error instanceof Error ? error.message : String(error));
    }
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="glass-card flex max-h-[90dvh] w-[calc(100%-2rem)] max-w-[calc(100%-2rem)] flex-col gap-0 overflow-hidden p-0 sm:max-w-[680px] md:max-w-[760px]">
        <DialogHeader className="shrink-0 px-4 pb-4 pt-4 sm:px-6 sm:pt-6">
          <div className="flex items-center gap-3 mb-2">
            <div className="p-2 rounded-full bg-primary/10">
              <Key className="h-5 w-5 text-primary" />
            </div>
            <DialogTitle>
              {apiKey?.id ? t("编辑平台密钥") : t("创建平台密钥")}
            </DialogTitle>
          </div>
          <DialogDescription>
            {t("配置网关访问凭据，您可以绑定特定模型、推理等级或自定义上游。")}
          </DialogDescription>
        </DialogHeader>

        <div className="grid min-h-0 flex-1 gap-5 overflow-y-auto px-4 py-4 sm:px-6">
          {!isServiceReady ? (
            <Alert>
              <Info />
              <AlertDescription>{unavailableMessage}</AlertDescription>
            </Alert>
          ) : null}
          {isAdminMode && apiKey?.requiresRouteReview ? (
            <Alert>
              <Info />
              <AlertDescription>
                {t("此 Key 升级后需要重新选择上游池，保存后才能启用。")}
              </AlertDescription>
            </Alert>
          ) : null}
          <div className="grid grid-cols-2 gap-4 items-start">
            <div className="grid gap-2 content-start">
              <Label htmlFor="name">{t("密钥名称 (可选)")}</Label>
              <Input
                id="name"
                placeholder={t("例如：主机房 / 测试")}
                value={name}
                disabled={!isServiceReady}
                onChange={(e) => setName(e.target.value)}
              />
            </div>
            <div className="grid gap-2 content-start">
              <Label htmlFor="api-key-upstream-provider">{t("上游池")}</Label>
              <Select
                value={upstreamProvider || null}
                onValueChange={handleUpstreamProviderChange}
                disabled={!isServiceReady || !isAdminMode}
              >
                <SelectTrigger id="api-key-upstream-provider" className="w-full">
                  <SelectValue placeholder={t("请选择上游池")}>
                    {(value) =>
                      value === "claude"
                        ? t("Claude 上游")
                        : value === "openai"
                          ? t("OpenAI 上游池")
                          : t("请选择上游池")
                    }
                  </SelectValue>
                </SelectTrigger>
                <SelectContent align="start">
                  <SelectGroup>
                    <SelectItem value="openai">{t("OpenAI 上游池")}</SelectItem>
                    <SelectItem value="claude">{t("Claude 上游")}</SelectItem>
                  </SelectGroup>
                </SelectContent>
              </Select>
            </div>
            {isAdminMode ? (
            <>
            <div className="grid gap-2 content-start">
              <Label>{t("轮转策略")}</Label>
              <Select
                value={rotationStrategy}
                onValueChange={(val) => {
                  if (!val) return;
                  setRotationStrategy(val);
                  if (upstreamProvider === "claude") {
                    setAggregateApiId("");
                    setModelSlug("");
                  }
                }}
                disabled={!isServiceReady || !upstreamProvider}
              >
                <SelectTrigger className="w-full">
                  <SelectValue>
                    {(value) =>
                      t(ROTATION_STRATEGY_LABELS[String(value || "")] || "账号轮转")
                    }
                  </SelectValue>
                </SelectTrigger>
                <SelectContent align="start">
                    <SelectGroup>
                  <SelectItem value="account_rotation">{t("账号轮转")}</SelectItem>
                  <SelectItem value="aggregate_api_rotation">
                    {t("聚合API轮转")}
                  </SelectItem>
                  {upstreamProvider !== "claude" ? (
                  <>
                  <SelectItem value="hybrid_rotation">
                    {t("混合轮转（账号优先）")}
                  </SelectItem>
                  <SelectItem value="hybrid_aggregate_first_rotation">
                    {t("混合轮转（聚合优先）")}
                  </SelectItem>
                  </>
                  ) : null}
                </SelectGroup>
              </SelectContent>
            </Select>
            </div>
            <p className="col-span-2 -mt-1 text-[11px] text-muted-foreground">
              {upstreamProvider === "claude"
                ? (claudeUsesAggregate
                  ? t("Claude API 轮转使用已启用的 Claude API 上游；与订阅账号池和 OpenAI 池隔离。")
                  : t("Claude 平台 Key 只在已启用的 Claude 订阅账号间轮转，与 OpenAI 账号池隔离。"))
                : t(
                "账号轮转只走账号池；聚合API轮转只走聚合API；混合轮转（账号优先）先走账号池，账号耗尽后使用聚合API兜底；混合轮转（聚合优先）先走聚合API，聚合不可用时回落账号池。",
              )}
            </p>
            </>
            ) : null}
          </div>

          {isAdminMode && claudeUsesAggregate ? (
            <div className="grid gap-2">
              <Label htmlFor="api-key-claude-upstream">{t("优先 Claude API 上游")}</Label>
              <Select
                value={aggregateApiId || null}
                onValueChange={(value) => {
                  setAggregateApiId(String(value || ""));
                  setModelSlug("");
                }}
                disabled={!isServiceReady || claudeUpstreams.length === 0}
              >
                <SelectTrigger id="api-key-claude-upstream" className="w-full">
                  <SelectValue placeholder={t("请选择可用的 Claude API 上游")}>
                    {(value) => {
                      const selected = claudeUpstreams.find((api) => api.id === value);
                      return selected?.supplierName || selected?.id || t("请选择可用的 Claude API 上游");
                    }}
                  </SelectValue>
                </SelectTrigger>
                <SelectContent align="start"><SelectGroup>
                  {claudeUpstreams.map((api) => (
                    <SelectItem key={api.id} value={api.id}>{api.supplierName || api.id}</SelectItem>
                  ))}
                </SelectGroup></SelectContent>
              </Select>
            </div>
          ) : null}

          {!apiKey?.id ? (
            <div className="grid gap-2">
              <Label htmlFor="customKey">{t("自定义 API Key (可选)")}</Label>
              <Input
                id="customKey"
                type="password"
                autoComplete="off"
                spellCheck={false}
                placeholder={t("留空则自动生成")}
                value={customKey}
                disabled={!isServiceReady}
                onChange={(e) => setCustomKey(e.target.value)}
              />
              <p className="text-[11px] text-muted-foreground">
                {t(
                  "用于复用固定的客户端 Key；填写后将按该值创建平台密钥，留空则继续随机生成。",
                )}
              </p>
            </div>
          ) : null}

          {isAdminMode && usesAccountPlanFilter ? (
            <div className="grid gap-2">
              <Label>{t("账号计划筛选")}</Label>
              <Select
                value={accountPlanFilter}
                onValueChange={(val) => val && setAccountPlanFilter(val)}
                disabled={!isServiceReady}
              >
                <SelectTrigger className="w-full">
                  <SelectValue>
                    {(value) =>
                      t(
                        ACCOUNT_PLAN_FILTER_LABELS[String(value || "")] ||
                          "全部账号",
                      )
                    }
                  </SelectValue>
                </SelectTrigger>
                <SelectContent align="start">
                    <SelectGroup>
                  {Object.entries(ACCOUNT_PLAN_FILTER_LABELS).map(
                    ([value, label]) => (
                      <SelectItem key={value} value={value}>
                        {t(label)}
                      </SelectItem>
                    ),
                  )}
                  </SelectGroup>
                </SelectContent>
              </Select>
              <p className="text-[11px] text-muted-foreground">
                {t(
                  "仅对账号轮转和混合轮转生效，可限制这把平台密钥只从指定账号计划类型中选路由账号。",
                )}
              </p>
            </div>
          ) : null}

          {isAdminMode && usesAccountPlanFilter ? (
            <div className="grid gap-2">
              <Label>{t("账号分组筛选")}</Label>
              <Select
                value={
                  accountGroupFilter
                    ? accountGroupOptionValue(accountGroupFilter)
                    : ALL_ACCOUNT_GROUPS_VALUE
                }
                onValueChange={(value) => {
                  if (!value) return;
                  setAccountGroupFilter(
                    value === ALL_ACCOUNT_GROUPS_VALUE
                      ? ""
                      : accountGroupNameFromOption(value),
                  );
                }}
                disabled={!isServiceReady}
              >
                <SelectTrigger className="w-full">
                  <SelectValue>
                    {() => accountGroupFilter || t("全部分组")}
                  </SelectValue>
                </SelectTrigger>
                <SelectContent align="start">
                  <SelectGroup>
                    <SelectItem value={ALL_ACCOUNT_GROUPS_VALUE}>
                      {t("全部分组")}
                    </SelectItem>
                    {accountGroupOptions.map((groupName) => (
                      <SelectItem
                        key={groupName}
                        value={accountGroupOptionValue(groupName)}
                      >
                        {groupName}
                      </SelectItem>
                    ))}
                  </SelectGroup>
                </SelectContent>
              </Select>
              <p className="text-[11px] text-muted-foreground">
                {accountGroupOptions.length > 0
                  ? t(
                      "仅在选中的自定义账号分组内轮转；与账号计划筛选同时设置时，账号必须同时满足两项条件。",
                    )
                  : t(
                      "尚未配置账号分组。请先在 OpenAI 账号池中编辑账号并填写分组。",
                    )}
              </p>
            </div>
          ) : null}

          {memberOwnershipEnabled ? (
          <div className="grid gap-2">
            <Label>{t("归属成员")}</Label>
            <Select
              value={ownerUserId || "__none__"}
              onValueChange={(val) =>
                setOwnerUserId(val === "__none__" ? "" : String(val || ""))
              }
              disabled={!isServiceReady || billableUsers.length === 0}
            >
              <SelectTrigger className="w-full">
                <SelectValue placeholder={t("选择可分发成员")}>
                  {(value) => {
                    const id = String(value || "");
                    if (!id || id === "__none__") return t("未分配");
                    return appUserLabel(billableUsersById.get(id));
                  }}
                </SelectValue>
              </SelectTrigger>
              <SelectContent align="start">
                    <SelectGroup>
                <SelectItem value="__none__">{t("未分配")}</SelectItem>
                {billableUsers.map((user) => (
                  <SelectItem key={user.id} value={user.id}>
                    {appUserLabel(user)}
                  </SelectItem>
                ))}
                </SelectGroup>
              </SelectContent>
            </Select>
            <p className="text-[11px] text-muted-foreground">
              {distributionEnabled
                ? t("额度分发开启时，平台 Key 必须归属到一个成员钱包。")
                : t("未开启额度分发时可先不分配，开启后再补齐归属。")}
            </p>
          </div>
          ) : null}

          {isAdminMode ? (
            <div className="grid gap-2">
              <Label>{t("滚动 7 天周限额 (USD)")}</Label>
              <div className="grid grid-cols-1 gap-2 sm:grid-cols-[minmax(0,1fr)_160px]">
                <Select
                  value={weeklyLimitMode}
                  onValueChange={(value) => {
                    if (value === "default" || value === "unlimited" || value === "custom") {
                      setWeeklyLimitMode(value);
                    }
                  }}
                  disabled={!isServiceReady}
                >
                  <SelectTrigger className="w-full">
                    <SelectValue>
                      {(value) =>
                        value === "unlimited"
                          ? t("无限制（免除 7 天周限额）")
                          : value === "custom"
                            ? t("自定义周上限 (USD)")
                            : t("跟随全局默认")
                      }
                    </SelectValue>
                  </SelectTrigger>
                  <SelectContent align="start">
                    <SelectGroup>
                      <SelectItem value="default">{t("跟随全局默认")}</SelectItem>
                      <SelectItem value="unlimited">{t("无限制（免除 7 天周限额）")}</SelectItem>
                      <SelectItem value="custom">{t("自定义周上限 (USD)")}</SelectItem>
                    </SelectGroup>
                  </SelectContent>
                </Select>
                {weeklyLimitMode === "custom" ? (
                  <Input
                    id="weeklyLimitUsd"
                    inputMode="decimal"
                    min={0}
                    placeholder={t("例如：480")}
                    value={weeklyLimitUsdValue}
                    disabled={!isServiceReady}
                    onChange={(e) =>
                      setWeeklyLimitUsdValue(sanitizeQuotaLimitValue(e.target.value))
                    }
                  />
                ) : null}
              </div>
              <p className="text-[11px] text-muted-foreground">
                {weeklyLimitMode === "unlimited"
                  ? t("设为无限制后，网关与看板将免除该 Key 的滚动 7 天美元周限额，仅保留下方可选的总 Token 上限。")
                  : weeklyLimitMode === "custom"
                    ? t("覆盖全局默认滚动 7 天周上限，同步生效于网关鉴权、/v1/usage 与只读看板。")
                    : t("默认沿用网关全局滚动 7 天美元周上限（通常为 $480.00，环境变量设为 0 时全局不限）。")}
              </p>
            </div>
          ) : null}

          <div className="grid gap-2">
            <Label htmlFor="quotaLimitTokens">{t("总额度限制 (Token，可选)")}</Label>
            <div className="grid grid-cols-[minmax(0,1fr)_92px] gap-2">
              <Input
                id="quotaLimitTokens"
                inputMode="decimal"
                min={0}
                placeholder={t("不填表示不限制")}
                value={quotaLimitValue}
                disabled={!isServiceReady}
                onChange={(e) =>
                  setQuotaLimitValue(sanitizeQuotaLimitValue(e.target.value))
                }
              />
              <Select
                value={quotaLimitUnit}
                onValueChange={(value) =>
                  handleQuotaLimitUnitChange(value as QuotaLimitUnit)
                }
                disabled={!isServiceReady}
              >
                <SelectTrigger className="w-full">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent align="end">
                    <SelectGroup>
                  <SelectItem value="k">{t("K")}</SelectItem>
                  <SelectItem value="m">{t("M")}</SelectItem>
                  </SelectGroup>
                </SelectContent>
              </Select>
            </div>
            <p className="text-[11px] text-muted-foreground">
              {quotaLimitTokenPreview === null
                ? t(
                    "达到上限后，这把平台密钥的新请求会被拒绝；已在途请求会按完成后的真实用量继续统计。",
                  )
                : `${t("折算")} ${quotaLimitTokenPreview.toLocaleString(
                    "zh-CN",
                  )} Token ≈ ${formatQuotaLimitUsd(quotaLimitUsdPreview)} (${t(
                    "按",
                  )} $${QUOTA_LIMIT_REFERENCE_PRICE_USD_PER_1K_TOKENS.toFixed(
                    2,
                  )} / 1K Token ${t("参考估算")})`}
            </p>
          </div>

          <div className="grid grid-cols-2 gap-4">
            <div className="grid gap-2 content-start">
              <Label>{t("协议类型")}</Label>
              <Select
                value={protocolType}
                onValueChange={(val) => val && setProtocolType(val)}
                disabled={!isServiceReady}
              >
                <SelectTrigger className="w-full">
                  <SelectValue>
                    {() => t(protocolLabel)}
                  </SelectValue>
                </SelectTrigger>
                <SelectContent align="start">
                    <SelectGroup>
                  <SelectItem value="openai_compat">
                    {t(protocolLabel)}
                  </SelectItem>
                  </SelectGroup>
                </SelectContent>
              </Select>
              <p className="min-h-[32px] text-[11px] text-muted-foreground">
                {claudeUsesSubscription
                  ? t("Claude 订阅池支持 POST /v1/messages、POST /v1/responses、本地估算的 POST /v1/messages/count_tokens 和 GET /v1/models；不支持 POST /v1/chat/completions。")
                  : claudeUsesAggregate
                    ? t("Claude API 聚合的可用接口取决于所选上游；请按实际模型路由和上游协议接入。")
                    : <>{t("默认按路径通配：")}<code>/v1/messages*</code> {t("走 Claude 语义，")}<code>/v1beta/models/*:generateContent</code> {t("这类路径走 Gemini 语义，其它标准路径走 Codex / OpenAI 语义。")}</>}
              </p>
            </div>
            <div className="grid gap-2 content-start">
              <Label>{t("绑定模型 (可选)")}</Label>
              <Select
                value={modelSlug}
                onValueChange={(val) => val && setModelSlug(val)}
                disabled={!isServiceReady || memberClaudeModelIsReadOnly}
              >
                <SelectTrigger className="w-full">
                  <SelectValue placeholder={t("跟随请求")}>
                    {(value) => {
                      const nextValue = String(value || "").trim();
                      if (!nextValue || nextValue === "auto") return t("跟随请求");
                      const resolvedModel = findBestMatchingModel(
                        memberClaudeModelIsReadOnly ? models?.models || [] : providerModels,
                        nextValue,
                      ) ||
                        (apiKey?.modelSlug === nextValue
                          ? findBestMatchingModel(models?.models || [], nextValue)
                          : null);
                      return resolvedModel?.displayName || modelLabelMap[nextValue] || nextValue;
                    }}
                  </SelectValue>
                </SelectTrigger>
                <SelectContent align="start">
                    <SelectGroup>
                  <SelectItem value="auto">{t("跟随请求")}</SelectItem>
                  {visibleModels.map((model) => (
                    <SelectItem key={model.slug} value={model.slug}>
                      {model.displayName || model.slug}
                    </SelectItem>
                  ))}
                  </SelectGroup>
                </SelectContent>
              </Select>
              <p className="text-[11px] text-muted-foreground">
                {memberClaudeModelIsReadOnly
                  ? t("此 Claude Key 的绑定模型由管理员管理，当前只能查看。")
                  : t("选择“跟随请求”时，会使用请求体里的实际模型；请求日志展示的是最终生效模型。")}
              </p>
            </div>
          </div>

          {upstreamProvider !== "claude" ? (
          <div className="grid grid-cols-2 gap-4">
            <div className="grid gap-2 content-start">
              <Label>{t("推理等级 (可选)")}</Label>
              <Select
                value={reasoningEffort}
                onValueChange={(val) => val && setReasoningEffort(val)}
                disabled={!isServiceReady}
              >
                <SelectTrigger className="w-full">
                    <SelectValue placeholder={t("跟随请求等级")}>
                    {(value) => {
                      const nextValue = String(value || "").trim();
                      if (!nextValue) return t("跟随请求等级");
                      return t(REASONING_LABELS[nextValue] || nextValue);
                    }}
                  </SelectValue>
                </SelectTrigger>
                <SelectContent align="start">
                    <SelectGroup>
                  <SelectItem value="auto">{t("跟随请求")}</SelectItem>
                  <SelectItem value="low">{t("低 (low)")}</SelectItem>
                  <SelectItem value="medium">{t("中 (medium)")}</SelectItem>
                  <SelectItem value="high">{t("高 (high)")}</SelectItem>
                  <SelectItem value="xhigh">{t("极高 (xhigh)")}</SelectItem>
                  <SelectItem value="max">{t("最大 (max)")}</SelectItem>
                  </SelectGroup>
                </SelectContent>
              </Select>
              <p className="min-h-[32px] text-[11px] text-muted-foreground">
                {t("会覆盖请求里的 reasoning effort。Ultra 由 Codex 客户端负责编排，网关覆盖最多设置为 max。")}
              </p>
            </div>
            <div className="grid gap-2 content-start">
              <Label>{t("服务等级 (可选)")}</Label>
              <Select
                value={serviceTier}
                onValueChange={(val) => val && setServiceTier(val)}
                disabled={!isServiceReady}
              >
                <SelectTrigger className="w-full">
                    <SelectValue placeholder={t("跟随请求")}>
                    {(value) => {
                      const nextValue = String(value || "").trim();
                      if (!nextValue) return t("跟随请求");
                      return t(SERVICE_TIER_LABELS[nextValue] || nextValue);
                    }}
                  </SelectValue>
                </SelectTrigger>
                <SelectContent align="start">
                    <SelectGroup>
                  <SelectItem value="auto">{t("跟随请求")}</SelectItem>
                  <SelectItem value="default">{t("标准 (Standard)")}</SelectItem>
                  <SelectItem value="fast">{t("快速 (Fast)")}</SelectItem>
                  <SelectItem value="ultrafast">{t("超快 (Ultrafast)")}</SelectItem>
                  <SelectItem value="flex">{t("弹性 (Flex)")}</SelectItem>
                  </SelectGroup>
                </SelectContent>
              </Select>
              <p className="text-[11px] text-muted-foreground">
                {t("Standard 会强制标准速度；Fast 会映射为上游 priority；Ultrafast 与 Flex 会按原值透传，是否可用取决于模型和上游；未设置时跟随请求。")}
              </p>
            </div>
          </div>
          ) : null}

          {generatedKey && (
            <div className="space-y-2 pt-4 border-t">
              <Label className="text-xs text-primary flex items-center gap-1.5">
                <ShieldCheck className="h-3.5 w-3.5" /> {t("平台密钥已生成")}
              </Label>
              <div className="flex gap-2">
                <Input
                  value={generatedKey}
                  readOnly
                  className="font-mono text-sm bg-primary/5"
                />
                <Button
                  variant="outline"
                  onClick={() => void copyKey()}
                  disabled={!generatedKey}
                >
                  <Clipboard className="h-4 w-4" />
                </Button>
              </div>
            </div>
          )}
        </div>

        <DialogFooter className="mx-0 mb-0 shrink-0 rounded-none px-4 sm:px-6">
          <DialogClose
            className={buttonVariants({ variant: "ghost" })}
            type="button"
          >
            {generatedKey ? t("关闭") : t("取消")}
          </DialogClose>
          {!generatedKey && (
            <Button
              onClick={handleSave}
              disabled={!isServiceReady || isLoading}
            >
              {isLoading ? t("保存中...") : t("完成")}
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
