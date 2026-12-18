//! System-wide `#![no_std]` Chinese Pinyin Input Method Engine (`PinyinIme`).
//!
//! Serves ALL WMOS GUI text inputs globally (WMOS QQ, Google Chrome, TextEdit,
//! Finder inline rename, Spotlight Search, and the iOS 18 / iPadOS 18 Touch Virtual Keyboard).
//! Supports multi-character common phrases, prefix prediction, full A-Z single syllables,
//! candidate pagination (`<` / `>` or `-` / `=`), and `Space` / `1..=6` commit.

use alloc::string::String;
use alloc::vec::Vec;

/// High-frequency multi-character Chinese phrases prioritized before single characters.
const PHRASE_DICT: [(&str, &[&str]); 76] = [
    ("nihao", &["你好", "拟好"]),
    ("zhongguo", &["中国"]),
    ("pingguo", &["苹果"]),
    ("hongmeng", &["鸿蒙"]),
    ("wmos", &["威梦系统", "WMOS"]),
    ("xitong", &["系统"]),
    ("diannao", &["电脑"]),
    ("shouji", &["手机"]),
    ("pingban", &["平板"]),
    ("zhuomian", &["桌面"]),
    ("wenjian", &["文件"]),
    ("shipin", &["视频"]),
    ("yinyue", &["音乐"]),
    ("zhaopian", &["照片"]),
    ("xiangce", &["相册"]),
    ("wangye", &["网页"]),
    ("liulanqi", &["浏览器"]),
    ("liaotian", &["聊天"]),
    ("shezhi", &["设置"]),
    ("zhongduan", &["终端"]),
    ("fangda", &["访达"]),
    ("bianqian", &["便签"]),
    ("shangdian", &["商店"]),
    ("yingyin", &["影音"]),
    ("chaoji", &["超级终端", "超级"]),
    ("geikong", &["隔空投送"]),
    ("kongtou", &["空投", "隔空投送"]),
    ("jianqie", &["剪贴板", "剪切"]),
    ("jianqieban", &["剪贴板"]),
    ("liuzhuan", &["任务流转", "流转"]),
    ("jieli", &["多端接力", "接力"]),
    ("lingdong", &["灵动岛"]),
    ("fenping", &["分屏"]),
    ("suoping", &["锁屏"]),
    ("tianqi", &["天气"]),
    ("rili", &["日历"]),
    ("shijian", &["时间"]),
    ("kuaile", &["快乐"]),
    ("xiexie", &["谢谢"]),
    ("zaijian", &["再见"]),
    ("zaoshang", &["早上好", "早上"]),
    ("wanshang", &["晚上好", "晚上"]),
    ("huanying", &["欢迎"]),
    ("chenggong", &["成功"]),
    ("kaishi", &["开始"]),
    ("wancheng", &["完成"]),
    ("feichang", &["非常"]),
    ("keyi", &["可以"]),
    ("meiyou", &["没有"]),
    ("shenme", &["什么"]),
    ("women", &["我们"]),
    ("nimen", &["你们"]),
    ("tamen", &["他们", "她们"]),
    ("zheli", &["这里"]),
    ("nali", &["那里"]),
    ("xianzai", &["现在"]),
    ("jintian", &["今天"]),
    ("mingtian", &["明天"]),
    ("zuotian", &["昨天"]),
    ("xihuan", &["喜欢"]),
    ("shiyong", &["使用"]),
    ("gongzuo", &["工作"]),
    ("xuexi", &["学习"]),
    ("kaifa", &["开发"]),
    ("chengxu", &["程序"]),
    ("daima", &["代码"]),
    ("wangluo", &["网络"]),
    ("lianjie", &["连接"]),
    ("tongzhi", &["通知"]),
    ("jianpan", &["键盘"]),
    ("chukong", &["触控"]),
    ("liangdu", &["亮度"]),
    ("yinliang", &["音量"]),
    ("bizhi", &["壁纸"]),
    ("anquan", &["安全"]),
    ("shuju", &["数据"]),
];

/// Full A-Z common Chinese single-character syllable dictionary.
const SYLLABLE_DICT: [(&str, &str); 218] = [
    ("a", "啊阿呵"),
    ("ai", "爱矮挨哎"),
    ("an", "安按案暗岸"),
    ("ang", "昂"),
    ("ao", "奥傲熬"),
    ("ba", "把八吧巴爸"),
    ("bai", "白百拜败摆"),
    ("ban", "版板半办班"),
    ("bang", "帮棒榜绑"),
    ("bao", "保报包宝暴"),
    ("bei", "北备被杯背"),
    ("ben", "本笨奔"),
    ("bi", "壁比笔必毕"),
    ("bian", "编便变边遍"),
    ("biao", "表标飙"),
    ("bie", "别憋"),
    ("bin", "宾滨"),
    ("bing", "并冰病饼"),
    ("bo", "播波博伯拨"),
    ("bu", "不部步布补"),
    ("ca", "擦"),
    ("cai", "菜彩才采猜"),
    ("can", "参餐残"),
    ("cang", "藏仓舱"),
    ("cao", "操草槽"),
    ("ce", "测策侧"),
    ("ceng", "层曾"),
    ("cha", "查差茶插"),
    ("chai", "拆柴"),
    ("chan", "产单禅"),
    ("chang", "长常场厂唱"),
    ("chao", "超朝潮抄"),
    ("che", "车撤彻"),
    ("chen", "陈晨沉称"),
    ("cheng", "成程城承称"),
    ("chi", "吃持尺迟池"),
    ("chong", "重充冲虫"),
    ("chou", "抽筹"),
    ("chu", "出初除处触"),
    ("chuan", "传穿船串"),
    ("chuang", "窗创床"),
    ("chui", "吹垂"),
    ("chun", "春纯"),
    ("ci", "次此词磁"),
    ("cong", "从聪"),
    ("cu", "粗促"),
    ("cun", "存村寸"),
    ("cuo", "错措"),
    ("da", "大打达答搭"),
    ("dai", "代带待袋戴"),
    ("dan", "单但担弹淡"),
    ("dang", "当档党"),
    ("dao", "到道导倒刀岛"),
    ("de", "的得地德"),
    ("deng", "等灯登"),
    ("di", "地第底低敌递"),
    ("dian", "电点店典"),
    ("diao", "调掉吊"),
    ("die", "叠碟"),
    ("ding", "定订顶"),
    ("dong", "动东冬懂"),
    ("dou", "都豆斗"),
    ("du", "度读独毒都"),
    ("duan", "端短段断"),
    ("dui", "对队堆"),
    ("dun", "顿盾"),
    ("duo", "多朵躲"),
    ("e", "额俄恶"),
    ("en", "恩嗯"),
    ("er", "二而儿耳"),
    ("fa", "发法罚"),
    ("fan", "反返翻饭繁"),
    ("fang", "方放房防仿访"),
    ("fei", "飞非费废"),
    ("fen", "分份粉"),
    ("feng", "风封峰丰"),
    ("fo", "佛"),
    ("fu", "服复副福付符"),
    ("ga", "嘎"),
    ("gai", "改该概盖"),
    ("gan", "干感敢赶"),
    ("gang", "刚港纲"),
    ("gao", "高告搞稿"),
    ("ge", "个各格歌哥隔"),
    ("gei", "给"),
    ("gen", "跟根"),
    ("geng", "更耕"),
    ("gong", "工公共功供"),
    ("gou", "构购够狗"),
    ("gu", "古固故鼓"),
    ("gua", "挂瓜"),
    ("guai", "怪乖"),
    ("guan", "关管观馆"),
    ("guang", "广光"),
    ("gui", "规归鬼柜贵"),
    ("gun", "滚"),
    ("guo", "国过果"),
    ("ha", "哈"),
    ("hai", "海还害"),
    ("han", "汉寒含"),
    ("hang", "行航"),
    ("hao", "好号毫"),
    ("he", "和合何河核"),
    ("hei", "黑"),
    ("hen", "很狠"),
    ("heng", "横恒"),
    ("hong", "红宏洪鸿"),
    ("hou", "后候厚"),
    ("hu", "护互户湖虎"),
    ("hua", "化花画话华滑"),
    ("huai", "坏怀"),
    ("huan", "还换欢环"),
    ("huang", "黄皇晃"),
    ("hui", "会回汇灰"),
    ("hun", "混婚"),
    ("huo", "或活火货获"),
    ("ji", "机及记集级极即"),
    ("jia", "家加价假夹"),
    ("jian", "件建间见简键剪"),
    ("jiang", "将讲江降"),
    ("jiao", "教交叫角校"),
    ("jie", "界结接解节捷"),
    ("jin", "进今金近紧"),
    ("jing", "经京精静净"),
    ("jiu", "就九久旧酒"),
    ("ju", "据局具举居"),
    ("juan", "卷捐"),
    ("jue", "决觉绝"),
    ("jun", "均军"),
    ("ka", "卡咖"),
    ("kai", "开凯"),
    ("kan", "看刊"),
    ("kang", "康抗"),
    ("kao", "考靠"),
    ("ke", "可科克客课"),
    ("ken", "肯"),
    ("kong", "空控恐"),
    ("kou", "口扣"),
    ("ku", "库酷苦"),
    ("kua", "跨夸"),
    ("kuai", "快块"),
    ("kuan", "宽款"),
    ("kuang", "框况"),
    ("kui", "亏"),
    ("kun", "困"),
    ("kuo", "扩阔"),
    ("la", "拉啦"),
    ("lai", "来"),
    ("lan", "蓝栏览"),
    ("lang", "浪朗"),
    ("lao", "老劳"),
    ("le", "了乐"),
    ("lei", "类累雷"),
    ("leng", "冷"),
    ("li", "里理力立利历离"),
    ("lian", "连联练脸"),
    ("liang", "量两亮凉"),
    ("liao", "聊料了"),
    ("lie", "列裂"),
    ("lin", "林邻临"),
    ("ling", "零领灵另"),
    ("liu", "流留六浏"),
    ("long", "龙隆"),
    ("lou", "楼漏"),
    ("lu", "路录绿陆"),
    ("luan", "乱"),
    ("lun", "论轮"),
    ("luo", "落逻络"),
    ("lv", "绿律率滤"),
    ("ma", "吗马码妈"),
    ("mai", "买卖迈"),
    ("man", "满慢曼"),
    ("mang", "忙盲"),
    ("mao", "猫毛冒"),
    ("me", "么"),
    ("mei", "没美每媒梅"),
    ("men", "们门"),
    ("meng", "梦蒙盟"),
    ("mi", "密米迷秘"),
    ("mian", "面免棉"),
    ("miao", "秒描妙"),
    ("min", "民敏"),
    ("ming", "明名命"),
    ("mo", "模默摩末"),
    ("mu", "目木幕母"),
    ("na", "那拿哪"),
    ("nai", "耐奶"),
    ("nan", "南难男"),
    ("nao", "脑闹"),
    ("ne", "呢"),
    ("nei", "内"),
    ("neng", "能"),
    ("ni", "你拟尼泥"),
    ("nian", "年念"),
    ("niang", "娘"),
    ("niao", "鸟"),
    ("nin", "您"),
    ("ning", "宁凝"),
    ("niu", "牛钮"),
    ("nong", "农浓"),
    ("nu", "努怒"),
    ("nuan", "暖"),
    ("nv", "女"),
    ("o", "哦欧"),
    ("ou", "欧偶"),
    ("pa", "怕爬"),
    ("pai", "拍排牌派"),
    ("pan", "盘判"),
    ("pang", "旁"),
    ("pao", "跑泡"),
    ("pei", "配培赔"),
    ("pen", "喷"),
    ("peng", "朋碰"),
    ("pi", "批皮匹"),
    ("pian", "片偏篇"),
    ("piao", "票飘"),
    ("pin", "拼品频"),
    ("ping", "屏平评苹"),
];

const SYLLABLE_DICT_TAIL: [(&str, &str); 105] = [
    ("po", "破坡"),
    ("pu", "普铺谱"),
    ("qi", "起期其器企奇"),
    ("qia", "恰"),
    ("qian", "前千签浅潜"),
    ("qiang", "强墙抢"),
    ("qiao", "桥巧敲"),
    ("qie", "切且"),
    ("qin", "亲勤"),
    ("qing", "请清轻青晴"),
    ("qiu", "求球秋"),
    ("qu", "去区取曲趣"),
    ("quan", "全权圈"),
    ("que", "确缺却"),
    ("qun", "群"),
    ("ran", "然燃"),
    ("rang", "让"),
    ("rao", "绕"),
    ("re", "热"),
    ("ren", "人任认忍"),
    ("reng", "仍"),
    ("ri", "日"),
    ("rong", "容融荣"),
    ("rou", "柔肉"),
    ("ru", "如入"),
    ("ruan", "软"),
    ("rui", "锐瑞"),
    ("run", "润"),
    ("ruo", "若弱"),
    ("sa", "撒"),
    ("sai", "赛"),
    ("san", "三散"),
    ("sang", "桑"),
    ("sao", "扫"),
    ("se", "色"),
    ("sen", "森"),
    ("sha", "沙杀"),
    ("shai", "晒筛"),
    ("shan", "山删闪善"),
    ("shang", "上商赏尚"),
    ("shao", "少烧稍"),
    ("she", "设社射涉"),
    ("shen", "深身神审什"),
    ("sheng", "生声省升胜"),
    ("shi", "是时事使式试视实"),
    ("shou", "手收受首授"),
    ("shu", "数书树属输"),
    ("shua", "刷"),
    ("shuang", "双爽"),
    ("shui", "水谁睡"),
    ("shun", "顺瞬"),
    ("shuo", "说硕"),
    ("si", "思四私司丝"),
    ("song", "送松"),
    ("sou", "搜"),
    ("su", "速素苏诉"),
    ("suan", "算酸"),
    ("sui", "随岁碎虽"),
    ("sun", "损"),
    ("suo", "所锁缩索"),
    ("ta", "他她它塔"),
    ("tai", "台太态"),
    ("tan", "谈探弹坦"),
    ("tang", "堂糖"),
    ("tao", "套讨逃"),
    ("te", "特"),
    ("teng", "腾"),
    ("ti", "提体题替"),
    ("tian", "天田添甜"),
    ("tiao", "条调跳"),
    ("tie", "贴铁"),
    ("ting", "停听厅挺"),
    ("tong", "统同通痛铜"),
    ("tou", "投头透"),
    ("tu", "图土突吐"),
    ("tuan", "团"),
    ("tui", "推退"),
    ("tun", "吞"),
    ("tuo", "拖托脱"),
    ("wa", "瓦挖哇"),
    ("wai", "外"),
    ("wan", "完万晚玩网"),
    ("wang", "网王望往忘"),
    ("wei", "为位微未维威"),
    ("wen", "文问稳温闻"),
    ("wo", "我握卧"),
    ("wu", "无五物务误"),
    ("xi", "系西息喜洗细"),
    ("xia", "下夏"),
    ("xian", "先现线显限"),
    ("xiang", "想向像相响项"),
    ("xiao", "小效消笑校"),
    ("xie", "写些谢协斜"),
    ("xin", "新信心辛"),
    ("xing", "行型形星兴"),
    ("xiong", "兄雄"),
    ("xiu", "修休秀"),
    ("xu", "需许续序"),
    ("xuan", "选宣旋"),
    ("xue", "学雪"),
    ("xun", "寻迅询"),
    ("ya", "压亚雅"),
    ("yan", "演验颜研言"),
    ("yang", "样阳养扬"),
    ("yao", "要药遥摇"),
];

const SYLLABLE_DICT_YZ: [(&str, &str); 28] = [
    ("ye", "也业页夜叶"),
    ("yi", "一以已意议易移"),
    ("yin", "因音引印银"),
    ("ying", "应影营硬映"),
    ("yong", "用永勇拥"),
    ("you", "有由又右友游优"),
    ("yu", "与于语雨预域"),
    ("yuan", "元原员圆远源"),
    ("yue", "月越约乐悦"),
    ("yun", "云运允"),
    ("zai", "在再载灾"),
    ("zan", "赞暂"),
    ("zao", "早造噪"),
    ("ze", "则责择"),
    ("zen", "怎"),
    ("zeng", "增"),
    ("zhan", "展站占战"),
    ("zhang", "张长章账"),
    ("zhao", "照找招着"),
    ("zhe", "这者着"),
    ("zhen", "真针阵震"),
    ("zheng", "正政整证争"),
    ("zhi", "之纸制知指直值支置"),
    ("zhong", "中重种终钟"),
    ("zhou", "周轴洲"),
    ("zhu", "主注住助著"),
    ("zhuan", "转专传"),
    ("zhuang", "装状撞"),
];

const SYLLABLE_DICT_Z2: [(&str, &str); 7] = [
    ("zhuo", "桌捉着"),
    ("zi", "自子字资"),
    ("zong", "总宗纵"),
    ("zou", "走"),
    ("zu", "组足族祖"),
    ("zui", "最嘴"),
    ("zuo", "做作左座坐"),
];

/// Global Chinese Pinyin IME state shared across all apps and the Touch Virtual Keyboard.
pub struct PinyinIme {
    enabled: bool,
    buf: String,
    page: usize,
}

impl PinyinIme {
    pub const fn new() -> Self {
        Self {
            enabled: false,
            buf: String::new(),
            page: 0,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        if !on {
            self.buf.clear();
            self.page = 0;
        }
        crate::serial_println!("[wmos] ime enabled={}", self.enabled);
    }

    pub fn toggle(&mut self) -> bool {
        let next = !self.enabled;
        self.set_enabled(next);
        next
    }

    pub fn buffer(&self) -> &str {
        self.buf.as_str()
    }

    pub fn has_composition(&self) -> bool {
        self.enabled && !self.buf.is_empty()
    }

    pub fn clear(&mut self) {
        self.buf.clear();
        self.page = 0;
    }

    pub fn push_char(&mut self, b: u8) -> bool {
        if !self.enabled || !b.is_ascii_lowercase() || self.buf.len() >= 14 {
            return false;
        }
        self.buf.push(b as char);
        self.page = 0;
        true
    }

    pub fn backspace(&mut self) -> bool {
        if self.buf.is_empty() {
            return false;
        }
        self.buf.pop();
        self.page = 0;
        true
    }

    pub fn next_page(&mut self, page_size: usize) {
        let total = self.all_candidates().len();
        if page_size > 0 && (self.page + 1) * page_size < total {
            self.page += 1;
        }
    }

    pub fn prev_page(&mut self) {
        if self.page > 0 {
            self.page -= 1;
        }
    }

    fn lookup_syllable(key: &str) -> Option<&'static str> {
        for table in [
            &SYLLABLE_DICT[..],
            &SYLLABLE_DICT_TAIL[..],
            &SYLLABLE_DICT_YZ[..],
            &SYLLABLE_DICT_Z2[..],
        ] {
            if let Some((_, cands)) = table.iter().find(|&&(k, _)| k == key) {
                return Some(cands);
            }
        }
        None
    }

    fn prefix_syllable(prefix: &str) -> Option<&'static str> {
        for table in [
            &SYLLABLE_DICT[..],
            &SYLLABLE_DICT_TAIL[..],
            &SYLLABLE_DICT_YZ[..],
            &SYLLABLE_DICT_Z2[..],
        ] {
            if let Some((_, cands)) = table.iter().find(|&&(k, _)| k.starts_with(prefix)) {
                return Some(cands);
            }
        }
        None
    }

    /// Collects ranked UTF-8 candidates: exact phrases -> exact single chars -> prefix phrases -> prefix chars.
    pub fn all_candidates(&self) -> Vec<String> {
        fn push_unique(out: &mut Vec<String>, s: String) {
            if !out.iter().any(|x| x == &s) && out.len() < 24 {
                out.push(s);
            }
        }
        let mut out: Vec<String> = Vec::new();
        if self.buf.is_empty() {
            return out;
        }
        let q = self.buf.as_str();

        // 1. Exact multi-character phrase match
        for &(k, phrases) in PHRASE_DICT.iter() {
            if k == q {
                for &p in phrases {
                    push_unique(&mut out, String::from(p));
                }
            }
        }
        // 2. Exact single-character syllable match
        if let Some(chars) = Self::lookup_syllable(q) {
            for ch in chars.chars() {
                let mut s = String::new();
                s.push(ch);
                push_unique(&mut out, s);
            }
        }
        // 3. Prefix phrase predictions (only when query >= 2 letters)
        if q.len() >= 2 {
            for &(k, phrases) in PHRASE_DICT.iter() {
                if k != q && k.starts_with(q) {
                    for &p in phrases {
                        push_unique(&mut out, String::from(p));
                    }
                }
            }
        }
        // 4. Prefix single-character fallback if still few matches
        if out.len() < 5 {
            if let Some(chars) = Self::prefix_syllable(q) {
                for ch in chars.chars() {
                    let mut s = String::new();
                    s.push(ch);
                    push_unique(&mut out, s);
                }
            }
        }
        out
    }

    /// Returns the active page slice of candidates (up to `page_size`) and `(has_prev, has_next)`.
    pub fn candidates_page(&self, page_size: usize) -> (Vec<String>, bool, bool) {
        let all = self.all_candidates();
        if page_size == 0 || all.is_empty() {
            return (Vec::new(), false, false);
        }
        let start = (self.page * page_size).min(all.len());
        let end = (start + page_size).min(all.len());
        let slice = all[start..end].to_vec();
        (slice, self.page > 0, end < all.len())
    }

    /// Commits a 0-based index from the active candidate page.
    pub fn select_page_index(&mut self, idx: usize, page_size: usize) -> Option<String> {
        let (page_items, _, _) = self.candidates_page(page_size);
        let picked = page_items.get(idx)?.clone();
        self.buf.clear();
        self.page = 0;
        crate::serial_println!("[wmos] ime commit len={}", picked.len());
        Some(picked)
    }

    /// Commits a 1-based digit (`1..=6`) from the active candidate page.
    pub fn select_digit(&mut self, idx_1_based: usize, page_size: usize) -> Option<String> {
        if idx_1_based == 0 {
            return None;
        }
        self.select_page_index(idx_1_based - 1, page_size)
    }

    /// Commits the top candidate (or raw ASCII buffer if no dictionary match).
    pub fn commit_first(&mut self) -> Option<String> {
        if let Some(s) = self.select_page_index(0, 6) {
            return Some(s);
        }
        if !self.buf.is_empty() {
            let raw = self.buf.clone();
            self.buf.clear();
            self.page = 0;
            return Some(raw);
        }
        None
    }

    /// Static helper for CLI testing (`ime test <pinyin>`).
    pub fn query_preview(pinyin: &str) -> Vec<String> {
        let mut tmp = Self::new();
        tmp.enabled = true;
        for b in pinyin.bytes() {
            tmp.push_char(b.to_ascii_lowercase());
        }
        tmp.all_candidates()
    }
}
