# 性能基准

在仓库根目录运行。使用相同机器、Rust 版本、编译参数和电源策略比较两次提交，等待其他构建完成。

```sh
cargo bench --locked -p alacrterm --bench workloads -- --save-baseline before
# 切换到包含相同基准的待测版本
cargo bench --locked -p alacrterm --bench workloads -- --baseline before
```

开发时可以用 `cargo bench --locked --profile dev -p alacrterm --bench workloads -- --test` 快速验证样本。开发构建的耗时不能代表发布版性能。

| 场景 | 测量范围 |
| --- | --- |
| ansi_output | 在三种终端尺寸下持续写入带颜色的 ANSI 数据，包含模拟器滚屏，不包含 SSH 网络与 GPU 绘制 |
| scrollback_search | 预先填充 1 万或 10 万行，每十行匹配一次，测量预编译正则的全历史遍历，不包含锁等待与高亮 |
| rank_history | 排序 1000 条历史候选，排除输入克隆时间 |
| save_sessions | 在临时目录更新已有的 1000 条会话，包含文件解析和原子写入，受文件系统影响 |
| snapshot | 用实际终端解析器更新单行或清屏后重建快照，复用上一帧，不含 GPUI 绘制 |
| ssh_metadata | 扫描 1024 行彩色日志中的提示符、命令和目录信息，不含网络 |
| editor_save | 编辑 2000 行混合换行文本后编码、计算摘要并重建基线，不含磁盘和 SFTP |
| settings/patch | 在已解析的设置快照上更新建议选项并验证，不含文件读写 |

只使用合成数据，不读取实际会话、历史记录或系统密钥链。图形帧延迟、真实 SSH 吞吐量与多窗口内存仍需单独测量。
