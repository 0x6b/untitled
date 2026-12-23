## 地図データの読み込み

### 入力形式

座標は UTF-8 の CSV で保存します。[仕様書](https://example.org/docs/coordinates#format) の順序に従ってください。

| 列 | 型 | 例 |
| --- | --- | ---: |
| latitude | `f64` | 35.68 |
| longitude | `f64` | 139.76 |

### 変換の例

1. `points.csv` を開きます。
2. 見出し行を除き、空の行を読み飛ばします。

```rust
fn coordinates(csv: &str) -> impl Iterator<Item = (&str, &str)> {
    csv.lines().skip(1).filter_map(|line| line.split_once(','))
}
```

**注意**: 行末の改行コードが `CRLF` の場合も、ファイル全体を文字列に読み込んでから行単位で処理すると、最終列に余分な文字が残りません。
