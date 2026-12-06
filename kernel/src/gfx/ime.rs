use alloc::string::String;

/// Compact `#![no_std]` Pinyin Input Method Editor for TextEdit UTF-8 Chinese entry.
pub struct PinyinIme {
    enabled: bool,
    buf: String,
}

const PINYIN_DICT: [(&str, &str); 112] = [
    ("an", "安按案暗岸"),
    ("ai", "爱矮挨哎"),
    ("ba", "把八吧巴爸"),
    ("bai", "白百拜败摆"),
    ("ban", "版板半办班"),
    ("bao", "保报包宝暴"),
    ("bei", "北备被杯背"),
    ("ben", "本笨奔苯"),
    ("bi", "壁比笔必毕"),
    ("bian", "编便变边遍"),
    ("biao", "表标飙"),
    ("bing", "并冰病饼"),
    ("bu", "不部步布补"),
    ("cai", "菜彩才采猜"),
    ("can", "参餐残"),
    ("cao", "操草槽"),
    ("ce", "测策侧"),
    ("cha", "查差茶插"),
    ("chang", "长常场厂"),
    ("cheng", "成程城承称"),
    ("chi", "吃持尺迟"),
    ("chu", "出初除处触"),
    ("chuan", "传穿船串"),
    ("chuang", "窗创床"),
    ("ci", "次此词磁"),
    ("cong", "从聪"),
    ("cun", "存村寸"),
    ("cuo", "错措"),
    ("da", "大打达答"),
    ("dai", "代带待袋"),
    ("dan", "单但担弹淡"),
    ("dang", "当档党"),
    ("dao", "到道导倒刀"),
    ("de", "的得地德"),
    ("deng", "等灯登"),
    ("di", "地第底低敌"),
    ("dian", "电点店典"),
    ("diao", "调掉"),
    ("ding", "定订顶"),
    ("dong", "动东冬懂"),
    ("dou", "都豆斗"),
    ("du", "度读独毒都"),
    ("duan", "端短段断"),
    ("dui", "对队堆"),
    ("duo", "多朵躲"),
    ("er", "二而儿耳"),
    ("fa", "发法罚"),
    ("fan", "反返翻饭"),
    ("fang", "方放房防仿"),
    ("fei", "飞非费废"),
    ("fen", "分份粉"),
    ("feng", "风封峰"),
    ("fu", "服复副福"),
    ("gai", "改该概盖"),
    ("gan", "干感敢赶"),
    ("gao", "高告搞稿"),
    ("ge", "个各格歌哥"),
    ("geng", "更耕"),
    ("gong", "工公共功供"),
    ("gou", "构购够狗"),
    ("gu", "古固故鼓"),
    ("guan", "关管观馆"),
    ("guang", "广光"),
    ("gui", "规归鬼柜"),
    ("guo", "国过果"),
    ("hai", "海还害"),
    ("han", "汉寒含"),
    ("hao", "好号毫"),
    ("he", "和合何河核"),
    ("hei", "黑"),
    ("heng", "横恒"),
    ("hong", "红宏洪"),
    ("hou", "后候厚"),
    ("hu", "护互户湖虎"),
    ("hua", "化花画话华"),
    ("huan", "还换欢环"),
    ("huang", "黄皇晃"),
    ("hui", "会回汇灰"),
    ("huo", "或活火货"),
    ("ji", "机及记集级极"),
    ("jia", "家加价假"),
    ("jian", "件建间见简"),
    ("jiang", "将讲江降"),
    ("jiao", "教交叫角校"),
    ("jie", "界结接解节捷"),
    ("jin", "进今金近紧"),
    ("jing", "经京精静净"),
    ("jiu", "就九久旧酒"),
    ("ju", "据局具举居"),
    ("jue", "决觉绝"),
    ("kai", "开凯"),
    ("kan", "看刊"),
    ("ke", "可科克客课"),
    ("kong", "空控恐"),
    ("kuai", "快块"),
    ("kuan", "宽款"),
    ("lai", "来"),
    ("lan", "蓝栏览"),
    ("lao", "老劳"),
    ("le", "了乐"),
    ("lei", "类累雷"),
    ("li", "里理力立利历"),
    ("lian", "连联练脸"),
    ("liang", "量两亮凉"),
    ("lin", "林邻临"),
    ("ling", "零领灵另"),
    ("liu", "流留六"),
    ("lu", "路录绿"),
    ("ma", "吗马码妈"),
    ("men", "们门"),
    ("mian", "面免棉"),
    ("ming", "明名命"),
];

impl PinyinIme {
    pub fn new() -> Self {
        Self {
            enabled: false,
            buf: String::new(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn toggle(&mut self) -> bool {
        self.enabled = !self.enabled;
        if !self.enabled {
            self.buf.clear();
        }
        self.enabled
    }

    pub fn buffer(&self) -> &str {
        self.buf.as_str()
    }

    pub fn clear(&mut self) {
        self.buf.clear();
    }

    pub fn push_char(&mut self, b: u8) -> bool {
        if !self.enabled || !b.is_ascii_lowercase() || self.buf.len() >= 10 {
            return false;
        }
        self.buf.push(b as char);
        true
    }

    pub fn backspace(&mut self) -> bool {
        if self.buf.is_empty() {
            return false;
        }
        self.buf.pop();
        true
    }

    pub fn candidates(&self) -> &'static str {
        if self.buf.is_empty() {
            return "";
        }
        if let Some((_, cands)) = PINYIN_DICT.iter().find(|&&(k, _)| k == self.buf) {
            return cands;
        }
        for &(k, cands) in PINYIN_DICT.iter() {
            if k.starts_with(self.buf.as_str()) {
                return cands;
            }
        }
        match self.buf.as_str() {
            "ni" => "你拟尼泥",
            "wo" => "我握卧",
            "ta" => "他她它塔",
            "shi" => "是时事使式试",
            "she" => "设社射涉",
            "ruan" => "软",
            "shu" => "数书树属输",
            "shui" => "水谁睡",
            "tian" => "天田添甜",
            "tu" => "图土突吐",
            "wen" => "文问稳温闻",
            "xi" => "系西息喜洗细",
            "tong" => "统同通痛铜",
            "xing" => "行型形星兴",
            "xin" => "新信心辛",
            "yao" => "要药遥摇",
            "ye" => "也业页夜叶",
            "yi" => "一以已意议易",
            "yin" => "因音引印银",
            "ying" => "应影营硬",
            "yong" => "用永勇拥",
            "you" => "有由又右友游",
            "yu" => "与于语雨预域",
            "yuan" => "元原员圆远",
            "yue" => "月越约乐悦",
            "zai" => "在再载灾",
            "zhan" => "展站占战",
            "zhang" => "张长章账",
            "zhao" => "照找招着",
            "zhe" => "这者着",
            "zheng" => "正政整证争",
            "zhi" => "之纸制知指直值支置",
            "zhong" => "中重种终钟",
            "zhu" => "主注住助著",
            "zhuang" => "装状撞",
            "zhuo" => "桌捉着",
            "zi" => "自子字资",
            "zong" => "总宗纵",
            "zu" => "组足族祖",
            "zuo" => "做作左座坐",
            _ => "",
        }
    }

    pub fn select_digit(&mut self, idx_1_based: usize) -> Option<char> {
        if idx_1_based == 0 {
            return None;
        }
        let ch = self.candidates().chars().nth(idx_1_based - 1)?;
        self.buf.clear();
        Some(ch)
    }

    pub fn commit_first(&mut self) -> Option<char> {
        self.select_digit(1)
    }
}
