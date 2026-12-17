# AlphaMaker

## 1. 基本原则

- 使用简单、清晰、易维护的代码。
- 优先复用现有代码，避免重复实现。
- 不要过度设计，不引入不必要的依赖。
- 修改前先了解项目结构和现有实现。
- 不要修改与当前任务无关的代码。
- 注释简洁，只解释必要的逻辑。

## 2. Git 提交规范

**必须遵循 Conventional Commits。**

提交格式：

`<type>(<scope>): <description>`

常用类型：

- `feat`：新增功能
- `fix`：修复问题
- `refactor`：代码重构
- `perf`：性能优化
- `docs`：文档修改
- `test`：测试相关
- `chore`：其他维护工作

示例：

```text
feat(strategy): 添加OFI因子
fix(data): 修复缺失的市场数据
refactor(backtest): 简化收益率计算
perf(database): 优化查询性能
```

**提交要求：**

- 完成一个小功能，及时提交。
- 修复一个独立问题，及时提交。
- 不要累积大量修改后一次性提交。
- 一次提交只做一件事情。
- 提交前运行相关测试。
- 提交信息必须简洁、准确。
- 除了README.md之外的文档默认放到agent_docs/ 文件夹下面，并且加入.gitignore忽略

## 3. 开发流程

1. 先理解需求和现有代码。
2. 将大任务拆分成小任务。
3. 一次完成一个小功能。
4. 完成后及时测试。
5. 检查代码修改。
6. 立即使用 Conventional Commits 提交。
7. 继续下一个任务。


## 4. 数据库

### 4.1 聚源数据库（MySQL）

```ini
host = 192.168.0.238
port = 3306
database = gildata
user = luowenjie
password = oq(v3VVnA$n+cITWKo1O2*yd4CVBxp
```

主要用途：

- 股票、基金、债券、期货等金融数据。
- 上市公司基本信息。
- 财务报表及财务指标。
- 股本结构、分红、融资等公司行为。
- 行业、宏观经济数据。
- 公告、新闻及研究报告。

使用前先检查表结构和字段含义。

注意数据的报告日期和实际披露日期，避免未来数据泄漏。

### 4.2 历史行情数据库（ClickHouse）

```ini
host = 192.168.15.179
port = 19004 (clickhouse原生协议端口，效率会更快) 18123 (http端口，通用性更好)
database = cquote
user = ro_xuqishen
password = QSFRMAtC6fh6QBfWchgv6cNBDphSJEGP
```

**重要规则：**

- 使用distributed也就是分布式表
- 每日 18:00 之后更新当日行情。
- 不要使用带有 `rt` 后缀的表，这些表的数据有误。
- 查询前先检查表结构。
- 尽量使用日期和股票代码过滤数据。
- 避免不必要的全表扫描。

