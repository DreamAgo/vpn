/**
 * 列表筛选栏（声明式）。
 *
 * - 常用条件一行展示，其余收进「更多筛选」；
 * - 关键字输入防抖 350ms 后才写入 URL，避免每敲一个字发一次请求；
 * - 底部展示已生效条件的标签，可逐个移除或一键重置。
 */
import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { Badge, Button, Checkbox, DatePicker, Input, Select, Space, Tag, Typography } from 'antd';
import { FilterOutlined, ReloadOutlined, SearchOutlined, UpOutlined } from '@ant-design/icons';
import dayjs, { type Dayjs } from 'dayjs';

import type { FilterValues, UrlFilters } from '@/hooks/useUrlFilters';

export interface FilterOption {
  value: string;
  label: ReactNode;
  /** 标签中展示的纯文本（label 为 ReactNode 时用）。 */
  text?: string;
}

interface BaseField {
  /** 放进「更多筛选」折叠区。 */
  advanced?: boolean;
  width?: number;
}

export type FilterField = BaseField &
  (
    | { kind: 'search'; key: string; placeholder: string; label?: string }
    | { kind: 'text'; key: string; label: string; placeholder?: string }
    | {
        kind: 'select';
        key: string;
        label: string;
        options: FilterOption[];
        placeholder?: string;
        showSearch?: boolean;
        loading?: boolean;
      }
    | { kind: 'dateRange'; from: string; to: string; label: string; showTime?: boolean; placeholder?: [string, string] }
    | { kind: 'toggle'; key: string; label: string }
    /** 不渲染控件，只在已筛选标签中展示（如从其他页面跳转带来的 userId）。 */
    | { kind: 'hidden'; key: string; label: string; format?: (value: string, values: FilterValues) => string; clears?: string[] }
  );

interface Props {
  filters: UrlFilters;
  fields: FilterField[];
  /** 右侧额外内容（如导出按钮）。 */
  extra?: ReactNode;
}

/** 每次渲染时计算，避免跨天后「今天」仍指向旧日期。 */
const rangePresets = (): { label: string; value: [Dayjs, Dayjs] }[] => [
  { label: '今天', value: [dayjs().startOf('day'), dayjs().endOf('day')] },
  { label: '最近 24 小时', value: [dayjs().subtract(24, 'hour'), dayjs()] },
  { label: '最近 7 天', value: [dayjs().subtract(7, 'day').startOf('day'), dayjs().endOf('day')] },
  { label: '最近 30 天', value: [dayjs().subtract(30, 'day').startOf('day'), dayjs().endOf('day')] },
  { label: '最近 90 天', value: [dayjs().subtract(90, 'day').startOf('day'), dayjs().endOf('day')] },
];

function DebouncedSearch({
  value,
  placeholder,
  width,
  resetCount,
  onCommit,
}: {
  value?: string;
  placeholder: string;
  width?: number;
  resetCount: number;
  onCommit: (value: string) => void;
}) {
  const [text, setText] = useState(value ?? '');
  // URL 被外部改动（重置、移除标签、前进后退）时同步输入框；自己提交的值不回写，避免打断输入。
  const [synced, setSynced] = useState(value);
  const [committed, setCommitted] = useState<string | null>(null);
  if (value !== synced) {
    setSynced(value);
    if ((value ?? '') !== committed) setText(value ?? '');
  }
  // 重置时即使关键字本来就为空，也要清掉正在输入、尚未提交的文字。
  const [seenReset, setSeenReset] = useState(resetCount);
  if (resetCount !== seenReset) {
    setSeenReset(resetCount);
    setText(value ?? '');
  }

  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const commitRef = useRef(onCommit);
  // URL 中的最新值；防抖期间若被外部改动（重置、移除标签），放弃这次待提交的输入。
  const latestValue = useRef(value);
  const latestReset = useRef(resetCount);
  useEffect(() => {
    commitRef.current = onCommit;
    latestValue.current = value;
    latestReset.current = resetCount;
  });
  useEffect(() => () => {
    if (timer.current) clearTimeout(timer.current);
  }, []);

  const commit = (next: string) => {
    setCommitted(next);
    commitRef.current(next);
  };
  const schedule = (next: string) => {
    setText(next);
    if (timer.current) clearTimeout(timer.current);
    const base = value;
    const baseReset = resetCount;
    timer.current = setTimeout(() => {
      if (latestValue.current !== base || latestReset.current !== baseReset) return;
      commit(next.trim());
    }, 350);
  };

  return (
    <Input
      allowClear
      className="filter-search"
      prefix={<SearchOutlined style={{ color: 'var(--ink-faint)' }} />}
      placeholder={placeholder}
      value={text}
      style={{ width: width ?? 280 }}
      onChange={(e) => schedule(e.target.value)}
      onPressEnter={() => {
        if (timer.current) clearTimeout(timer.current);
        commit(text.trim());
      }}
    />
  );
}

/** 失焦或回车时提交的文本筛选（适合 ID、版本号等精确条件）。 */
function CommitInput({
  value,
  label,
  placeholder,
  width,
  onCommit,
}: {
  value?: string;
  label: string;
  placeholder?: string;
  width?: number;
  onCommit: (value: string) => void;
}) {
  const [text, setText] = useState(value ?? '');
  const [synced, setSynced] = useState(value);
  if (value !== synced) {
    setSynced(value);
    setText(value ?? '');
  }
  const submit = () => {
    if ((value ?? '') !== text.trim()) onCommit(text.trim());
  };
  return (
    <Input
      allowClear
      prefix={<span className="filter-prefix">{label}</span>}
      placeholder={placeholder ?? '回车确认'}
      value={text}
      style={{ width: width ?? 220 }}
      onChange={(e) => {
        setText(e.target.value);
        // 点清除按钮时立即生效
        if (e.type === 'click' && e.target.value === '') onCommit('');
      }}
      onBlur={submit}
      onPressEnter={submit}
    />
  );
}

function optionText(option: FilterOption | undefined, fallback: string): string {
  if (!option) return fallback;
  if (option.text) return option.text;
  return typeof option.label === 'string' ? option.label : fallback;
}

function formatDate(ms: string | undefined, withTime: boolean) {
  if (!ms) return '…';
  return dayjs(Number(ms)).format(withTime ? 'MM-DD HH:mm' : 'YYYY-MM-DD');
}

export function FilterBar({ filters, fields, extra }: Props) {
  const { values, set, reset, activeCount } = filters;
  const advancedFields = fields.filter((f) => f.advanced && f.kind !== 'hidden');
  const advancedActive = advancedFields.filter((f) =>
    f.kind === 'dateRange' ? values[f.from] || values[f.to] : values[f.key],
  ).length;
  const [expanded, setExpanded] = useState(advancedActive > 0);

  const chips = useMemo(() => {
    const out: { key: string; text: string; clear: FilterValues }[] = [];
    for (const field of fields) {
      if (field.kind === 'dateRange') {
        if (values[field.from] || values[field.to]) {
          out.push({
            key: field.from,
            text: `${field.label}：${formatDate(values[field.from], !!field.showTime)} ~ ${formatDate(values[field.to], !!field.showTime)}`,
            clear: { [field.from]: undefined, [field.to]: undefined },
          });
        }
        continue;
      }
      const value = values[field.key];
      if (!value) continue;
      let text: string;
      const clear: FilterValues = { [field.key]: undefined };
      switch (field.kind) {
        case 'select':
          text = optionText(field.options.find((o) => o.value === value), value);
          break;
        case 'toggle':
          text = '是';
          break;
        case 'hidden':
          text = field.format ? field.format(value, values) : value;
          for (const k of field.clears ?? []) clear[k] = undefined;
          break;
        default:
          text = value;
      }
      const label = field.kind === 'search' ? field.label ?? '关键字' : field.label;
      out.push({ key: field.key, text: `${label}：${text}`, clear });
    }
    return out;
  }, [fields, values]);

  const renderField = (field: FilterField) => {
    switch (field.kind) {
      case 'search':
        return (
          <DebouncedSearch
            key={field.key}
            value={values[field.key]}
            placeholder={field.placeholder}
            width={field.width}
            resetCount={filters.resetCount}
            onCommit={(v) => set({ [field.key]: v })}
          />
        );
      case 'text':
        return (
          <CommitInput
            key={field.key}
            value={values[field.key]}
            label={field.label}
            placeholder={field.placeholder}
            width={field.width}
            onCommit={(v) => set({ [field.key]: v })}
          />
        );
      case 'select':
        return (
          <Select
            key={field.key}
            allowClear
            showSearch={field.showSearch}
            optionFilterProp="text"
            loading={field.loading}
            prefix={<span className="filter-prefix">{field.label}</span>}
            placeholder={field.placeholder ?? '全部'}
            value={values[field.key]}
            options={field.options.map((o) => ({ ...o, text: optionText(o, o.value) }))}
            style={{ minWidth: field.width ?? 168 }}
            popupMatchSelectWidth={false}
            onChange={(v?: string) => set({ [field.key]: v })}
          />
        );
      case 'dateRange': {
        const from = values[field.from];
        const to = values[field.to];
        return (
          <DatePicker.RangePicker
            key={field.from}
            prefix={<span className="filter-prefix">{field.label}</span>}
            showTime={field.showTime ? { format: 'HH:mm' } : undefined}
            format={field.showTime ? 'YYYY-MM-DD HH:mm' : 'YYYY-MM-DD'}
            presets={rangePresets()}
            allowEmpty={[true, true]}
            placeholder={field.placeholder ?? ['开始', '结束']}
            value={[from ? dayjs(Number(from)) : null, to ? dayjs(Number(to)) : null]}
            onChange={(range) => {
              const start = range?.[0];
              const end = range?.[1];
              set({
                [field.from]: start ? String((field.showTime ? start : start.startOf('day')).valueOf()) : undefined,
                [field.to]: end ? String((field.showTime ? end : end.endOf('day')).valueOf()) : undefined,
              });
            }}
          />
        );
      }
      case 'toggle':
        return (
          <Checkbox
            key={field.key}
            className="filter-toggle"
            checked={values[field.key] === 'true'}
            onChange={(e) => set({ [field.key]: e.target.checked ? 'true' : undefined })}
          >
            {field.label}
          </Checkbox>
        );
      default:
        return null;
    }
  };

  const primary = fields.filter((f) => !f.advanced && f.kind !== 'hidden');

  return (
    <div className="filter-bar">
      <div className="filter-row">
        <div className="filter-fields">{primary.map(renderField)}</div>
        <Space size={8} className="filter-actions" wrap>
          {advancedFields.length > 0 && (
            <Button
              icon={expanded ? <UpOutlined /> : <FilterOutlined />}
              onClick={() => setExpanded((v) => !v)}
            >
              {expanded ? '收起' : '更多筛选'}
              {!expanded && advancedActive > 0 && (
                <Badge count={advancedActive} size="small" style={{ marginLeft: 6 }} color="var(--accent)" />
              )}
            </Button>
          )}
          <Button icon={<ReloadOutlined />} disabled={activeCount === 0} onClick={reset}>
            重置
          </Button>
          {extra}
        </Space>
      </div>
      {expanded && advancedFields.length > 0 && (
        <div className="filter-row filter-advanced">
          <div className="filter-fields">{advancedFields.map(renderField)}</div>
        </div>
      )}
      {chips.length > 0 && (
        <div className="filter-chips">
          <Typography.Text type="secondary" className="filter-chips-label">
            已筛选
          </Typography.Text>
          {chips.map((chip) => (
            <Tag key={chip.key} closable className="filter-chip" onClose={(e) => {
              e.preventDefault();
              set(chip.clear);
            }}>
              {chip.text}
            </Tag>
          ))}
          <Button type="link" size="small" onClick={reset}>
            清除全部
          </Button>
        </div>
      )}
    </div>
  );
}
