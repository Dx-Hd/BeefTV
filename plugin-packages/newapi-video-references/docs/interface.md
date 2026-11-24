# 多图请求与结果

创建路径为 `POST /v1/videos`，鉴权使用渠道的 Bearer 凭据。请求使用 JSON。按顺序将公网 HTTPS 参考图地址放入 `images` 数组，`seconds` 使用十进制字符串表示输出秒数。`metadata.ratio`、`metadata.resolution` 和 `metadata.generate_audio` 分别表示画幅、分辨率和声音开关。

```json
{
  "model": "配置的模型标识",
  "prompt": "让两张图中的物件同时出现在桌面上",
  "seconds": "4",
  "images": ["https://example.org/first.png", "https://example.org/second.png"],
  "metadata": { "ratio": "16:9", "resolution": "720p", "generate_audio": false }
}
```

团队网站会将本次任务引用的图片上传至已配置的对象存储。使用私有桶时，服务端为每张图片签发临时 HTTPS 下载链接。

用创建响应的任务 ID 请求 `GET /v1/videos/{id}`。任务完成后读取返回的视频地址，或下载 `GET /v1/videos/{id}/content`。本协议提交普通参考图。关键帧、蒙版、参考视频和参考音频需要各自支持这些素材角色的协议。

[New API 豆包视频接口](https://github.com/QuantumNous/new-api-plugins/blob/main/plugins/tasks/doubao/README.zh-CN.md)
