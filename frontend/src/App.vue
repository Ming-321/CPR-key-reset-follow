<script setup lang="ts">
import type { DisplayTimezone, Link, Sample, Snapshot } from './api/modules/follow'
import { BaseButton, BaseCheckbox, BaseIconButton, BaseModal, BaseSelect, BaseSwitch, BaseTag } from '@codex-proxy/ui'
import { ArrowLeft, ChevronRight, Plus, RefreshCw, Settings } from '@lucide/vue'
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import { command, load } from './api/modules/follow'
import { displayDate, money, percent, resolveTimezone, timezoneLabel } from './display'

const data = ref<Snapshot>()
const busy = ref(false)
const error = ref('')
const modal = ref('')
const selected = ref('')
const keyId = ref('')
const accountId = ref('')
const preview = ref<Sample>()
const previewError = ref('')
const previewBusy = ref(false)
const acknowledge = ref(false)
const settingsOpen = ref(false)
const draftEarly = ref(true)
const draftTimezone = ref<DisplayTimezone>('browser')
const saved = ref(false)
const timezones = [
  { value: 'browser', label: '跟随浏览器' },
  { value: 'Asia/Shanghai', label: '北京时间（UTC+8）' },
  { value: 'UTC', label: 'UTC' },
]
const timezone = computed(() => resolveTimezone(data.value?.state.display_timezone || 'browser'))
const timezoneText = computed(() => timezoneLabel(timezone.value))
const draftTimezoneText = computed(() => timezoneLabel(resolveTimezone(draftTimezone.value)))
const modalOpen = computed({ get: () => !!modal.value, set: (value) => {
  if (!value)
    modal.value = ''
} })
const rows = computed(() => Object.values(data.value?.state.links || {}))
const link = computed(() => data.value?.state.links[selected.value])
const account = (l: Link) => data.value?.accounts.find(a => a.account_id === l.account_id)
const accountName = (l: Link) => account(l)?.name?.trim() || account(l)?.email || '账号已删除'
const observation = (l: Link) => data.value?.state.accounts[l.account_id]
const sample = (l: Link) => observation(l)?.sample || l.baseline
const budget = (l: Link) => data.value?.budgets[l.key_id]
const keyName = (l: Link) => data.value?.keys.find(k => k.id === l.key_id)?.name || 'Key 已删除'
const date = (value: number | null | undefined, full = false) => displayDate(value, timezone.value, full)
function status(l: Link) {
  if (l.pending?.kind === 'window')
    return '待恢复'
  if (l.paused)
    return '已暂停'
  if (l.pending)
    return ['confirm', 'changed'].includes(l.pending.kind) ? '等待确认' : '需处理'
  const failure = observation(l)?.failure_since
  if (failure != null && Date.now() - failure >= 3600000)
    return '需处理'
  if (l.phase.kind === 'settling')
    return '等待固定'
  return budget(l)?.weekly_resets_at_ms === sample(l).reset && sample(l).reset > Date.now() ? '已对齐' : '等待对齐'
}
const tone = (l: Link) => ({ 已对齐: 'success', 等待对齐: 'neutral', 等待固定: 'neutral', 等待确认: 'warning', 待恢复: 'danger', 需处理: 'danger', 已暂停: 'neutral' } as const)[status(l)]
const actionable = (l: Link) => ['等待确认', '待恢复', '需处理'].includes(status(l))
const needs = computed(() => rows.value.filter(actionable))
const keys = computed(() => (data.value?.keys || []).map(k => ({ value: k.id, label: k.name, disabled: !!data.value?.state.links[k.id], description: data.value?.state.links[k.id] ? `已关联 ${account(data.value.state.links[k.id])?.name || '账号'}` : undefined })))
const accounts = computed(() => (data.value?.accounts || []).map(a => ({ value: a.account_id, label: a.name || a.email || a.account_id, description: (a.provider_id !== 'openai' || a.authentication_kind !== 'oauth') ? '仅支持 Codex 账号周窗口' : a.name !== a.email ? a.email || undefined : undefined, disabled: (a.provider_id !== 'openai' || a.authentication_kind !== 'oauth') })))
function openSettings() {
  draftEarly.value = data.value!.state.early_auto
  draftTimezone.value = data.value!.state.display_timezone || 'browser'
  error.value = ''
  saved.value = false
  settingsOpen.value = true
}
function closeSettings() {
  settingsOpen.value = false
  error.value = ''
  saved.value = false
}
async function saveSettings() {
  if (busy.value)
    return
  busy.value = true
  error.value = ''
  saved.value = false
  let committed = false
  try {
    await command({ action: 'settings', version: data.value?.version, enabled: draftEarly.value, display_timezone: draftTimezone.value })
    committed = true
    data.value = await load()
    saved.value = true
  }
  catch (e) {
    const message = (e as Error).message
    // 保留草稿，更新状态版本，管理员再次保存时不必丢掉已填写的设置。
    try {
      data.value = await load()
    }
    catch { /* 保留原始错误供用户重试。 */ }
    error.value = committed ? `设置已保存，但页面刷新失败：${message}` : message
  }
  finally { busy.value = false }
}
watch([draftEarly, draftTimezone], () => {
  saved.value = false
})
async function refresh() {
  try {
    data.value = await load()
    error.value = ''
  }
  catch (e) { error.value = (e as Error).message }
}
function open(kind: string, l?: Link) {
  selected.value = l?.key_id || ''
  modal.value = kind
  acknowledge.value = false
  error.value = ''
  if (kind === 'add') {
    keyId.value = ''
    accountId.value = ''
    preview.value = undefined
    previewError.value = ''
  }
}
async function act(action: string, extra: object = {}, close = true) {
  if (busy.value)
    return
  busy.value = true
  error.value = ''
  try {
    await command({ action, key_id: selected.value, version: data.value?.version, acknowledge: acknowledge.value, ...extra })
    if (close)
      modal.value = ''
    await refresh()
  }
  catch (e) { error.value = (e as Error).message }
  finally { busy.value = false }
}
let previewGeneration = 0
watch(accountId, async (id) => {
  const generation = ++previewGeneration
  preview.value = undefined
  previewError.value = ''
  if (!id)
    return
  previewBusy.value = true
  try {
    const result = await command({ action: 'preview', account_id: id })
    if (generation === previewGeneration)
      preview.value = result.sample
  }
  catch (e) {
    if (generation === previewGeneration)
      previewError.value = (e as Error).message
  }
  finally {
    if (generation === previewGeneration)
      previewBusy.value = false
  }
})
let timer: ReturnType<typeof setInterval>
onMounted(() => {
  refresh()
  timer = setInterval(() => {
    if (!document.hidden && !modal.value && !busy.value && !settingsOpen.value)
      refresh()
  }, 30000)
})
onUnmounted(() => clearInterval(timer))
</script>

<template>
  <main class="panel">
    <template v-if="settingsOpen">
      <div class="settings-heading">
        <BaseButton :disabled="busy" @click="closeSettings">
          <ArrowLeft :size="16" />返回关联列表
        </BaseButton>
        <h2>插件设置</h2>
        <p class="muted">
          设置对所有管理员生效
        </p>
      </div>
      <form class="settings-form" @submit.prevent="saveSettings">
        <section class="setting-row">
          <div>
            <h3>提前重置时自动对齐</h3>
            <p>账号提前重置后，按新周期重新计算 Key 周用量</p>
            <p class="muted">
              关闭后需要手动确认；正常换周仍自动处理
            </p>
          </div>
          <BaseSwitch v-model="draftEarly" label="提前重置时自动对齐" :disabled="busy" />
        </section>
        <section class="setting-row timezone-setting">
          <div>
            <h3>显示时区</h3><p class="muted">
              仅影响页面上的时间显示，不改变额度重置时间
            </p>
          </div>
          <div class="timezone-input">
            <BaseSelect v-model="draftTimezone" :options="timezones" :disabled="busy" aria-label="显示时区" /><small>当前显示：{{ draftTimezoneText }}</small>
          </div>
        </section>
        <p v-if="error" role="alert" class="error">
          {{ error }}
        </p>
        <div class="settings-actions">
          <span v-if="saved" role="status" class="saved">设置已保存</span>
          <BaseButton :disabled="busy" @click="closeSettings">
            取消
          </BaseButton>
          <BaseButton variant="primary" :loading="busy" @click="saveSettings">
            保存设置
          </BaseButton>
        </div>
      </form>
    </template>
    <template v-else>
      <p v-if="error && !modal" role="alert" class="error">
        {{ error }} <BaseButton size="sm" @click="refresh">
          重试
        </BaseButton>
      </p>
      <div class="toolbar">
        <div><span class="count">{{ rows.length }} 个关联</span><small class="timezone-caption">时间：{{ timezoneText }}</small></div>
        <div class="tools toolbar-actions">
          <BaseIconButton label="刷新列表" title="刷新列表，不检查账号额度" :disabled="busy" @click="refresh">
            <RefreshCw :size="17" />
          </BaseIconButton>
          <BaseButton :disabled="busy || !data" @click="openSettings">
            <Settings :size="16" />设置
          </BaseButton>
          <BaseButton variant="primary" :disabled="busy || !data" @click="open('add')">
            <Plus :size="16" />添加关联
          </BaseButton>
        </div>
      </div>
      <div v-if="needs.length" class="banner">
        <span>{{ needs.length }} 个关联需要处理</span><BaseButton size="sm" @click="open('process', needs[0])">
          查看并处理
        </BaseButton>
      </div>
      <p v-if="!data && !error" class="empty" role="status">
        正在加载关联
      </p>
      <div v-else-if="data && !rows.length" class="empty">
        <p>尚未建立关联</p><small>选择 Key 和对应账号，开始跟随周额度重置</small><BaseButton variant="primary" @click="open('add')">
          <Plus :size="16" />添加关联
        </BaseButton>
      </div>
      <table v-else-if="data">
        <thead><tr><th>Key / 关联账号</th><th>本周用量</th><th>账号使用情况</th><th>周重置时间</th><th>状态</th><th><span class="sr-only">操作</span></th></tr></thead>
        <tbody>
          <tr v-for="l in rows" :key="l.key_id">
            <td class="identity">
              <strong>{{ keyName(l) }}</strong><small>{{ accountName(l) }}</small>
            </td>
            <td data-label="本周用量" class="numeric">
              <span v-if="budget(l)"><span class="amount">{{ money(budget(l)!.weekly_used_usd) }}</span><span class="limit"> / {{ Number(budget(l)!.weekly_limit_usd) === 0 ? '不限额' : money(budget(l)!.weekly_limit_usd) }}</span></span><span v-else class="muted">无法读取预算</span>
            </td>
            <td data-label="账号使用情况" class="numeric">
              {{ percent(sample(l).used) }}
            </td>
            <td data-label="周重置时间" class="reset-time">
              <span :title="date(sample(l).reset, true)">账号 {{ date(sample(l).reset) }}</span><small :title="date(budget(l)?.weekly_resets_at_ms, true)">Key {{ budget(l) ? date(budget(l)?.weekly_resets_at_ms) : '读取失败' }}</small><small v-if="observation(l)?.error">最近检查失败</small><small v-else-if="sample(l).reset <= Date.now()">等待账号更新周期</small>
            </td>
            <td data-label="状态">
              <div class="status">
                <BaseTag :type="tone(l)" size="sm">
                  {{ status(l) }}
                </BaseTag><BaseButton v-if="actionable(l)" size="sm" :disabled="busy" @click="open('process', l)">
                  处理
                </BaseButton>
              </div>
            </td>
            <td class="row-actions">
              <div class="tools">
                <BaseIconButton label="立即检查" title="立即检查账号额度" :disabled="busy || l.paused" @click="selected = l.key_id; act('check')">
                  <RefreshCw :size="16" />
                </BaseIconButton><BaseIconButton label="查看详情" title="查看详情" :disabled="busy" @click="open('detail', l)">
                  <ChevronRight :size="17" />
                </BaseIconButton>
              </div>
            </td>
          </tr>
        </tbody>
      </table>
    </template>
  </main>
  <BaseModal v-model="modalOpen" :title="({ add: '添加关联', detail: '关联详情', process: '处理关联', delete: '删除关联' })[modal] || '关联'" :dismissible="!busy" :draggable="false">
    <p v-if="error" role="alert" class="error">
      {{ error }}
    </p>
    <template v-if="modal === 'add'">
      <label class="field">Key<BaseSelect v-model="keyId" :options="keys" filterable placeholder="选择现有 Key" :disabled="busy" /></label>
      <p v-if="keyId && Number(data?.budgets[keyId]?.weekly_limit_usd) === 0" class="muted">
        该 Key 未设周限额，仍会按账号周期统计消费
      </p>
      <label class="field">额度来源账号<BaseSelect v-model="accountId" :options="accounts" filterable placeholder="选择账号名称或邮箱" :disabled="busy" /></label>
      <p v-if="previewBusy" role="status">
        正在识别周窗口
      </p><p v-else-if="previewError" class="error">
        {{ previewError }}
      </p><p v-else-if="preview">
        已识别 Codex 周窗口，上游预计重置 {{ date(preview.reset) }}
      </p>
    </template>
    <template v-else-if="link && modal === 'detail'">
      <h3>{{ keyName(link) }}</h3><h4>关联账号</h4><p>{{ accountName(link) }}</p><p v-if="account(link)?.email && account(link)?.email !== accountName(link)" class="muted">
        {{ account(link)?.email }}
      </p>
      <dl><dt>账号使用情况</dt><dd>{{ percent(sample(link).used) }}</dd><dt>账号预计重置</dt><dd>{{ date(sample(link).reset, true) }}</dd></dl>
      <h4>Key 本周用量</h4><p v-if="budget(link)">
        {{ money(budget(link)!.weekly_used_usd) }} / {{ Number(budget(link)!.weekly_limit_usd) === 0 ? '不限额' : money(budget(link)!.weekly_limit_usd) }}
      </p><p v-else>
        无法读取预算
      </p>
      <dl><dt>Key 周重置时间</dt><dd>{{ budget(link)?.weekly_resets_at_ms ? date(budget(link)!.weekly_resets_at_ms, true) : '尚未开启或已到期' }}</dd></dl>
      <p v-if="status(link) === '等待固定'" class="muted">
        账号的预计时间还在变化，{{ link.phase.reason ? '固定后对齐本周期' : '固定后建立基线，下次换周再对齐' }}
      </p>
      <p v-else-if="status(link) === '等待对齐'" class="muted">
        下一次确认换周时对齐，当前用量不变
      </p>
      <p v-else-if="link.pending?.kind === 'window'" class="error">
        请先恢复并交还周窗口，再暂停、删除关联或停用插件
      </p>
      <h4>最近事件</h4><p v-for="(event, index) in [...link.events].reverse()" :key="index" class="muted">
        {{ date(event.at) }} · {{ event.reason }}
      </p>
      <details>
        <summary>判定与诊断</summary><p>窗口 codex:604800s · 604800 秒</p><p>已确认周期结束 {{ date(link.baseline.reset, true) }}</p><p>最近样本 {{ date(sample(link).observed, true) }}</p><p v-if="link.pending">
          待处理原因 {{ link.pending.error || link.pending.reason }}
        </p><p v-if="link.pending?.before">
          重置前周用量 ${{ link.pending.before.weekly_used_usd }}
        </p><p v-if="budget(link)">
          完整金额：${{ budget(link)!.weekly_used_usd }} / {{ Number(budget(link)!.weekly_limit_usd) === 0 ? '不限额' : `$${budget(link)!.weekly_limit_usd}` }}
        </p><p>{{ link.pending?.error || observation(link)?.error }}</p>
      </details>
      <h4>操作</h4><div class="tools">
        <BaseButton :disabled="busy || link.pending?.kind === 'window'" @click="act(link.paused ? 'resume' : 'pause')">
          {{ link.paused ? '恢复并建立新基线' : '暂停关联' }}
        </BaseButton><BaseButton variant="destructive" :disabled="busy || link.pending?.kind === 'window'" @click="modal = 'delete'; acknowledge = false">
          删除关联
        </BaseButton>
      </div>
    </template>
    <template v-else-if="link && modal === 'process'">
      <h3>{{ keyName(link) }}</h3><p class="muted">
        {{ accountName(link) }}
      </p>
      <template v-if="link.pending?.kind === 'window'">
        <p>{{ link.pending.error || (link.pending.request?.window ? '设置周窗口的结果尚未确认' : '尚未确认 CPR 已接管周窗口') }}</p>
        <p class="muted">
          交还前请勿停用插件，否则到期后可能无法使用 Key。恢复只核对并继续原操作，不会清零
        </p>
      </template>
      <p v-else-if="link.pending?.kind === 'blocked'">
        {{ link.pending.error }}
      </p>
      <template v-else-if="link.pending?.kind === 'unknown'">
        <p>重置结果未知，已停止自动重试</p><p class="muted">
          保留现有用量并跳过会重新建立基线
        </p><BaseCheckbox v-model="acknowledge" label="我了解可能清掉期间新产生的消费" />
      </template>
      <template v-else-if="link.pending?.kind === 'changed'">
        <p>目标窗口标识或时长发生变化，已停止自动对齐</p>
        <p v-for="window in link.pending.windows" :key="window.key">
          {{ window.key }} · {{ window.window_seconds }} 秒 · {{ date(window.reset_at_ms, true) }}
        </p>
        <p class="muted">
          请在宿主检查账号套餐，恢复唯一 Codex 周窗口后再确认或更新基线
        </p>
      </template>
      <template v-else-if="link.pending?.kind === 'confirm'">
        <p>{{ link.pending.reason === 'early' ? '账号提前进入新周期，自动对齐开关已关闭' : '周期边界变化无法解释，需要你确认' }}</p><dl><dt>原边界</dt><dd>{{ date(link.baseline.reset, true) }}</dd><dt>新边界</dt><dd>{{ date(link.pending.sample.reset, true) }}</dd><dt>推算的新窗口起点</dt><dd>{{ date(link.pending.sample.reset - 604800000, true) }}</dd></dl><p class="muted">
          确认后按新周期统计用量，保留新周期内的消费
        </p>
      </template>
      <p v-else>
        {{ observation(link)?.error || '等待重新检查账号或读取周窗口，尚未修改预算' }}
      </p>
    </template>
    <template v-else-if="modal === 'delete'">
      <p>仅删除本插件的关联记录，不撤销已执行的重置</p><BaseCheckbox v-model="acknowledge" label="确认删除此关联" />
    </template>
    <template #footer>
      <span v-if="modal === 'add'" class="muted">只记录本周时间，下次换周再对齐</span><BaseButton :disabled="busy" @click="modal = ''">
        {{ modal === 'detail' ? '关闭' : '取消' }}
      </BaseButton>
      <BaseButton v-if="modal === 'add'" variant="primary" :loading="busy" :disabled="!keyId || !preview || previewBusy" @click="act('add', { key_id: keyId, account_id: accountId })">
        添加
      </BaseButton>
      <template v-if="modal === 'process' && link?.pending">
        <BaseButton v-if="link.pending.kind === 'window'" variant="primary" :loading="busy" @click="act('recover')">
          恢复并交还
        </BaseButton>
        <BaseButton v-else :disabled="busy" @click="act('skip')">
          {{ link.pending.kind === 'unknown' ? '保留现有用量并跳过' : '忽略并更新基线' }}
        </BaseButton>
        <BaseButton v-if="link.pending.kind === 'unknown'" variant="destructive" :disabled="!acknowledge || busy" @click="act('retry')">
          再清零一次
        </BaseButton>
        <BaseButton v-if="['confirm', 'changed'].includes(link.pending.kind)" variant="primary" :loading="busy" @click="act('confirm')">
          确认并对齐
        </BaseButton>
      </template>
      <BaseButton v-if="modal === 'process' && !link?.pending" :loading="busy" @click="act('check')">
        立即检查
      </BaseButton>
      <BaseButton v-if="modal === 'delete'" variant="destructive" :disabled="!acknowledge || busy" @click="act('delete')">
        删除关联
      </BaseButton>
    </template>
  </BaseModal>
</template>
