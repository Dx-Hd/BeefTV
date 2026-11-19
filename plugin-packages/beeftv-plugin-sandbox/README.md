# 离线生成沙箱（beeftv-plugin-sandbox）

不联网、不花钱的生成接口，用来在没有真实模型 Key 时跑通 BeefTV 的整条生成流水线。

- **图片**：纯 JS 现编一张 PNG，颜色随提示词变化，尺寸取自 `output.width/height` 或 `aspectRatio`，张数取自 `output.count`。
- **视频**：返回包内自带的一段占位短片（`placeholder.mp4`）。

提交即返回 `succeeded` 和内联 DataURL 结果，宿主无需轮询，全程不发出任何网络请求。

## 用法

1. 在「模型服务」里新增一个渠道，接口选「离线沙箱」，无需填写服务地址和 Key。
2. 读取模型，或手动添加 `sandbox-image`（图片）、`sandbox-video`（视频）。
3. 在画布或创作页像真实模型一样生成，得到的就是占位素材。

> 占位素材仅用于联调与演示，不是真实生成结果。