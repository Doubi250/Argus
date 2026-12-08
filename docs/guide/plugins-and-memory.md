# 电池功耗、内存清理与外部插件

本页介绍定制分支新增的三项扩展能力：电池充放电功耗指标、任务栏标准/深度内存清理，以及外部指标插件与本地 Magpie 网关集成。

## 电池充放电功耗（BatteryPower）

在**组件 → 任务栏监控 / 桌面监控 → 其他**中选择**电池功耗**后，可将实时充放电瓦数显示在任务栏或桌面悬浮窗中（充电显示为 `+W`，放电显示为 `-W`）。该指标复用系统电池硬件采样，无额外轮询开销。

## 内存清理（标准与深度模式）

提供标准释放（修剪当前用户会话进程工作集）与深度清理（通过管理员权限或 Argus 特权服务冲刷系统修改页列表并清空备用缓存列表）：

- **任务栏中键**：中键单击任务栏监控区域可触发一次标准清理；悬停**内存**指标卡片也可直接单击“内存清理”或“深度清理”。
- **任务栏右键面板与性能页**：在任务栏右键面板底部按钮及**性能 → 内存**页右上角可直接触发标准/深度清理并查看释放字节统计。
- **自动定期清理**：在**设置 → 数据 → 自动内存清理**中可设置触发阈值（70%–90%）、检查间隔、默认模式与跳过前台应用窗口。

> [!NOTE]
> 以标准用户身份执行深度清理依赖协议 v14 的 **Argus 特权服务**。从旧版本升级时，可在**设置 → 权限**中更新或重启特权服务后使用，无需重复弹出 UAC 提示。

## 外部插件与 Magpie 集成

在**设置 → 数据 → 外部插件与 Magpie 指标**中可管理后台外部数据源；采集到的指标在**组件**页与任务栏右键面板的**外部插件**分类中按需勾选、拖动调整分类或单项显示顺序并重命名。悬停任务栏读数可展开详细信息卡片；左键单击任务栏上的任意 Magpie 读数，可直接在该位置打开或收起 Magpie 托盘快捷面板。

### 内置 Magpie 数据源

启用后按设定周期读取本地网关（默认 `http://127.0.0.1:3425`）：

- `/v1/magpie/trace` 与 `/v1/magpie/concurrency`：实时网关路由（Traffic）状态、当前并发与排队、最近供应商/模型与耗时轨迹（默认开启，对应任务栏项 **Magpie 路由**）；
- `/v1/magpie/quotas?kept=1`：各模型账户额度百分比、限额窗口与剩余重置时间（始终携带 `?kept=1` 只读查询）；
- `/v1/magpie/usage/requests?period=today&limit=1`：当日 Token 合计、请求数、误差与最近模型；
- `/v1/magpie/concurrency`：活跃请求、工具与排队数。

### 自定义 JSON 插件（Command / HttpJson）

单击设置页中的“打开插件目录”（默认位于 `%APPDATA%\dev.argus.taskmanager\plugins\`），放入任意 `*.json` 清单文件即可生效。支持 `command` 与 `httpJson` 两种类型，输出单个对象、`{"items": [...]}` Envelope 或 `ExternalItem` 数组：

```json
{
  "id": "ps-sample",
  "name": "PowerShell 示例",
  "pollSeconds": 10,
  "kind": {
    "type": "command",
    "program": "pwsh",
    "args": [
      "-NoProfile",
      "-Command",
      "@{ id='handles'; label='Hnd'; name='总句柄数'; value=((Get-Process).HandleCount | Measure-Object -Sum).Sum.ToString() } | ConvertTo-Json -Compress"
    ],
    "timeoutSeconds": 3
  }
}
```
