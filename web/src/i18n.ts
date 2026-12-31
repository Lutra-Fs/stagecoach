// Every string a person can read. Keys are the English text; `{0}` is a placeholder.
// `Key` makes an untranslated string a compile error.
import type { MatterQuestion } from "./wire";
const questions = {
  "The to-do was deleted: not doing it, or deleted by mistake?": "这条待办已删除。是不再处理，还是误删了？",
  "You replied: is this step done?": "你已回复邮件。这一步完成了吗？",
  "Is your step done? Then I'll move it to waiting.": "你的这一步完成了吗？完成后我就改为等待对方。",
} as const;
const zh = {
  ...questions,
  "Some matter links need review. Ask to inspect the conflicting to-dos.": "部分事项关联需要核对，请让助手检查冲突的待办。",
  "Mail location unknown": "邮件位置未知",
  "Matter updated": "事项已更新",
  "Matter restored": "事项已恢复",
  "Answer saved. The next sync will record your decision.": "回答已保存。下次同步会记录你的决定。",
  "Move to waiting": "转为等待对方",
  "Keep open": "继续处理",
  "Not doing it": "不再处理",
  "Restore to-do": "恢复待办",
  "Needs you": "需要你处理",
  "Nothing needs you": "没有需要你处理的",
  "{0} of {1}": "{0} / {1}",
  "to-do": "待办",
  waiting: "等待对方",
  unsure: "不确定",
  "can't be judged": "无法判断",
  Open: "打开",
  Back: "返回",
  Archive: "归档",
  "Move to": "移到",
  Reply: "回复",
  "More": "更多",
  "Select mail first.": "先选择邮件。",
  "Select one mail to reply.": "回复需要只选一封邮件。",
  "Select mail from one folder.": "请只选择同一文件夹的邮件。",
  "Asked in the conversation: draft a reply.": "已在对话中请求起草回复。",
  "The request was not accepted. Ask in the conversation instead.":
    "请求未被接受，请直接在对话中说明。",
  "Draft a reply to “{0}” from {1}.": "给 {1} 的「{0}」起草一封回复。",
  "{0} moved to {1}": "{0} 封已移到 {1}",
  "{0} skipped": "{0} 封已跳过",
  "Moved back": "已移回",
  "Some of this did not finish. Check the changes before trying again.":
    "部分操作未完成，重试前请先查看变更。",
  Undo: "撤销",
  "Undo all": "全部撤销",
  Attachments: "附件",
  "Next part": "下一部分",
  "Recent changes": "最近的变更",
  "No recent changes": "暂无变更",
  "Waiting for your confirmation": "等待你确认",
  "Mail moves": "邮件移动",
  "Calendar change": "日程变更",
  Draft: "草稿",
  Change: "变更",
  Changes: "变更",
  Review: "查看",
  Refresh: "刷新",
  To: "收件人",
  Before: "之前",
  Proposed: "拟改为",
  "Add this event": "添加这个日程",
  "Change this to-do": "修改这个待办",
  completed: "已完成",
  "not completed": "未完成",
  "Change this event": "修改这个日程",
  "Delete this event": "删除这个日程",
  "Answer this invitation": "回复这个邀请",
  "Invitations go to {0} people.": "邀请会发给 {0} 人。",
  "Repeats": "重复",
  "Part of this is not shown yet. Load all of it before confirming.": "还有部分内容没显示，确认前请先全部加载。",
  "Show all": "全部显示",
  "The full text could not be loaded. Ask in the conversation instead.": "无法加载全文，请在对话中询问。",
  Calendar: "日历",
  "To-do list": "待办清单",
  "Overdue since {0}": "已过期（{0}）",
  "Due {0}": "截止 {0}",
  "{0} to-dos": "{0} 项待办",
  "{0} overdue": "{0} 项已过期",
  "{0} to-dos could not be read; check the calendar.": "{0} 项待办无法读取，请在日历中查看。",
  Done: "完成",
  "Add to to-dos": "加入待办",
  "Added to to-dos": "已加入待办",
  "Removed from to-dos": "已从待办移除",
  "Select one mail to add as a to-do.": "加入待办需要只选一封邮件。",
  Where: "地点",
  Attendees: "参与者",
  Send: "发送",
  Confirm: "确认",
  Discard: "丢弃",
  Edit: "修改",
  Message: "正文",
  "{0}: {1}": "{0}：{1}",
  Save: "保存",
  Cancel: "取消",
  "This cannot be undone.": "此操作无法撤销。",
  "Expires in {0} min": "{0} 分钟后过期",
  "Confirmation is not available here.": "此处无法确认。",
  "The outcome is uncertain. Check the mailbox or calendar; do not repeat it.":
    "结果不确定。请检查邮箱或日历，不要重复操作。",
  done: "已完成",
  undone: "已撤销",
  "waiting for you": "等待你确认",
  "in progress": "进行中",
  uncertain: "不确定",
  skipped: "已跳过",
  "not done": "未执行",
  discarded: "已丢弃",
  expired: "已过期",
  saved: "已保存",
  sent: "已发送",
  created: "新建",
  updated: "修改",
  deleted: "删除",
  restored: "恢复",
  Day: "当天",
  Week: "本周",
  Views: "视图",
  Decisions: "待处理",
  Agenda: "日程",
  Activity: "动态",
  "View agenda": "查看日程",
  "View activity": "查看动态",
  "Open questions": "待回复问题",
  "Move…": "移至…",
  Previous: "上一封",
  "Previous day": "前一天",
  Today: "今天",
  "Next day": "后一天",
  Subject: "主题",
  "All day": "全天",
  "Free until {0}": "空闲至 {0}",
  "Nothing scheduled": "没有安排",
  "{0} more": "还有 {0} 项",
  "Calendar not configured": "尚未配置日历",
  "The request did not go through. Try again; if it keeps failing, ask in the conversation.":
    "请求未成功。请重试；如果一直失败，请在对话中说明。",
  "Could not connect to the host. Reopen this card.": "无法连接宿主，请重新打开此卡片。",
  "Request cancelled.": "请求已取消。",
  "A newer version of this card is further down. This one is read-only.":
    "下方有更新的卡片，此卡片仅供查看。",
  "Loading…": "加载中…",
  "Trash": "删除",
  "Move to {0}": "移到{0}",
  "Events to review": "待确认的日程",
  "Event to review": "待确认的日程",
  "Not sorted yet": "尚未分类",
  "1 to-do": "1 项待办",
  "1 event to review": "1 项待确认的日程",
  "{0} events to review": "{0} 项待确认的日程",
  "1 unsure mail": "1 封不确定",
  "{0} unsure mails": "{0} 封不确定",
  "1 unjudgeable mail": "1 封无法判断",
  "{0} unjudgeable mails": "{0} 封无法判断",
  "{0} waiting for your confirmation": "{0} 项等待你确认",
  "{0} open questions": "{0} 个待回答的问题",
  "Event not confirmed": "日程时间尚未确认",
  "Event with attendees": "有参与者的日程",
  "Rescheduled event": "已改期的日程",
  "Cancelled event": "已取消的日程",
  "Event time missing or invalid": "日程时间缺失或无效",
  "Suggested: {0}": "建议：{0}",
  "Show message": "查看正文",
  "Review in conversation": "在对话中处理",
  "Skip": "跳过",
  "One at a time": "逐封处理",
  "List": "列表",
  "Nothing left to review": "暂时没有其他要处理的",
  "Start over": "回到开头",
  "Tap again to send": "再点一次发送",
  "Tap again to confirm": "再点一次确认",
  "Answer recorded.": "已记录你的回答。",
  "To-do marked done.": "待办已标记完成。",
  "To-do restored.": "待办已恢复。",
  "Draft saved.": "草稿已保存。",
  "Sent.": "已发送。",
  "Confirmed.": "已确认。",
  "Discarded.": "已丢弃。",
  "Undone.": "已撤销。",
  "Asked in the conversation: review the event.": "已在对话中请求处理这个日程。",
  "Review the event “{0}” at {1} from the mail “{2}” ({3}): create it, update the calendar, or tell me it is not ready.":
    "请处理邮件「{2}」（{3}）中提到的日程「{0}」（{1}）：创建、更新日历，或告诉我它还没定。",
} as const;
export type Key = keyof typeof zh;
export type T = (key: Key, ...args: (string | number)[]) => string;
const supported = new Set(["en", "zh"]);
export function resolvedLocale(locale?: string): string {
  if (typeof locale !== "string") return "en";
  const tag = locale.trim().replace(/_/g, "-");
  if (!tag) return "en";
  try {
    const [canonical] = Intl.getCanonicalLocales(tag);
    const primary = canonical?.split("-")[0].toLowerCase();
    return canonical && supported.has(primary) ? canonical : "en";
  } catch {
    return "en";
  }
}
export function translator(locale?: string): T {
  const chinese = resolvedLocale(locale).split("-")[0] === "zh";
  return (key, ...args) =>
    (chinese ? zh[key] ?? key : key).replace(/\{(\d)\}/g, (_, i) => String(args[+i] ?? ""));
}
export const keys = Object.keys(zh) as Key[];


/** Imported and older prompts are display text and may include literal placeholders. */
export function questionText(text: string, t: T): string {
  return Object.hasOwn(questions, text) ? t(text as keyof typeof questions) : text;
}
/** The answers a card can offer for a matter question, each in the person's words. */
export const answerLabels = {
  wait: "Move to waiting",
  keep_open: "Keep open",
  cancel: "Not doing it",
  restore: "Restore to-do",
} satisfies Record<MatterQuestion["answers"][number], Key>;
/** Of the answers a question takes, the ones the card has words for. */
export const offered = (q: MatterQuestion): MatterQuestion["answers"][number][] =>
  q.answers.filter((a) => Object.hasOwn(answerLabels, a));
