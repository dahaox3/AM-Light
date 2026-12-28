# bihua 手写笔画模型

作者为 [lantudou](https://huggingface.co/lantudou/bihua)。下表列出原始权重和对应的 SHA-256。两个文件均按原样保存。

| 原始文件 | 字节数 | SHA-256 |
| --- | ---: | --- |
| [full6-folia.bin](https://huggingface.co/lantudou/bihua/blob/59909dddf12ba3aadffb73dd1ecf71c48e1168b5/full6/full6-folia.bin) | 19,608,698 | `24361ecb2f048fe91a188018644090b2d39f09a239cd771c3ab89d87861c142c` |
| [own2-folia.bin](https://huggingface.co/lantudou/bihua/blob/59909dddf12ba3aadffb73dd1ecf71c48e1168b5/own2/own2-folia.bin) | 4,009,690 | `0dff64ec6b9a51b1782b2acebf358476aaa025b1c06fea9df0de388908404825` |

两份权重单独适用 [CC BY-NC-ND 4.0](https://creativecommons.org/licenses/by-nc-nd/4.0/)。请保留署名、来源和许可信息，仅限非商业用途，不得分发改编后的权重。插件代码的 AGPL 许可不覆盖这两份权重。作者对 Folia 官方版本的单独授权不适用于本移植版。

在插件根目录运行 `npm run build` 时，脚本校验原件并按原始字节顺序分段，以适应 AM-Light 单文件 16 MiB 的限制。播放器本地加载时按顺序拼回并再次核验。模型参数未改动。
