//! System-wide `#![no_std]` Dictionary-Grade Chinese Pinyin Input Method Engine (`PinyinIme`).
//!
//! Serves ALL WMOS GUI text inputs globally (WMOS QQ, Google Chrome, TextEdit,
//! Finder inline rename, Spotlight Search, and the iOS 18 / iPadOS 18 Touch Virtual Keyboard).
//! Supports built-in + external `/disk/ime/pinyin.dict` phrase dictionaries, Xiaohe Shuangpin
//! (小鹤双拼), Fuzzy Pinyin (模糊音), continuous multi-syllable DP + longest-prefix sentence
//! segmentation, frequency-adaptive user phrase dictionary persisted to `/disk/ime_user.dict`
//! (plus `/disk/ime/user_freq.cfg`), smart CJK punctuation pairing, candidate pagination,
//! and `Space` / `1..=6` commit.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;

pub const DEFAULT_PAGE_SIZE: usize = 6;
const MAX_CANDIDATES: usize = 36;
const MAX_USER_FREQ_ENTRIES: usize = 128;
const MAX_USER_PHRASE_ENTRIES: usize = 256;
const USER_PHRASE_DICT_PATH: &str = "disk/ime_user.dict";

struct ImeLock<T> {
    locked: AtomicBool,
    inner: UnsafeCell<T>,
}

unsafe impl<T> Sync for ImeLock<T> {}

static DISK_DICT: ImeLock<Option<BTreeMap<String, Vec<String>>>> = ImeLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

static GLOBAL_USER_FREQ: ImeLock<Option<Vec<(String, u32)>>> = ImeLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

static GLOBAL_USER_PHRASES: ImeLock<Option<Vec<(String, String, u32)>>> = ImeLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

static USER_DICT_LOADED: AtomicBool = AtomicBool::new(false);

struct ImeGuard<'a, T> {
    lock: &'a ImeLock<T>,
    saved_if: bool,
}

impl<'a, T> ImeGuard<'a, T> {
    fn acquire(lock: &'a ImeLock<T>) -> Self {
        let rflags: u64;
        unsafe {
            asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
        }
        let saved_if = (rflags & 0x200) != 0;
        cpu::cli();
        while lock
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self { lock, saved_if }
    }

    #[inline]
    fn inner_mut(&mut self) -> &mut T {
        unsafe { &mut *self.lock.inner.get() }
    }
}

impl<T> Drop for ImeGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

/// High-frequency multi-character Chinese phrases prioritized before single characters.
const PHRASE_DICT: &[(&str, &[&str])] = &[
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
    ("zhongduan", &["终端", "中断"]),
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
    ("shijie", &["世界"]),
    ("beijing", &["北京"]),
    ("shanghai", &["上海"]),
    ("shenzhen", &["深圳"]),
    ("guangzhou", &["广州"]),
    ("hangzhou", &["杭州"]),
    ("chengdu", &["成都"]),
    ("caozuo", &["操作"]),
    ("caozuoxitong", &["操作系统"]),
    ("neihe", &["内核"]),
    ("qudong", &["驱动"]),
    ("yingjian", &["硬件"]),
    ("ruanjian", &["软件"]),
    ("yingyong", &["应用"]),
    ("chuangkou", &["窗口"]),
    ("tubiao", &["图标"]),
    ("caidan", &["菜单"]),
    ("sousuo", &["搜索"]),
    ("xiazai", &["下载"]),
    ("shangchuan", &["上传"]),
    ("gengxin", &["更新"]),
    ("anzhuang", &["安装"]),
    ("xiezai", &["卸载"]),
    ("chongqi", &["重启"]),
    ("guanji", &["关机"]),
    ("xiumian", &["休眠"]),
    ("dianchi", &["电池"]),
    ("chongdian", &["充电"]),
    ("lanya", &["蓝牙"]),
    ("wuxian", &["无线"]),
    ("fuwuqi", &["服务器"]),
    ("kehuduan", &["客户端"]),
    ("jiami", &["加密"]),
    ("jiemi", &["解密"]),
    ("mima", &["密码"]),
    ("zhanghao", &["账号"]),
    ("denglu", &["登录"]),
    ("tuichu", &["退出"]),
    ("yunduan", &["云端"]),
    ("tongbu", &["同步"]),
    ("beifen", &["备份"]),
    ("huifu", &["恢复"]),
    ("bofang", &["播放"]),
    ("zanting", &["暂停"]),
    ("tingzhi", &["停止"]),
    ("kuaijin", &["快进"]),
    ("quantian", &["全天"]),
    ("quanping", &["全屏"]),
    ("xiaoxi", &["消息"]),
    ("fasong", &["发送"]),
    ("jieshou", &["接收"]),
    ("pengyou", &["朋友"]),
    ("gongsi", &["公司"]),
    ("xiangmu", &["项目"]),
    ("renwu", &["任务"]),
    ("jihua", &["计划"]),
    ("baogao", &["报告"]),
    ("wendang", &["文档"]),
    ("tupian", &["图片"]),
    ("yinpin", &["音频"]),
    ("shuru", &["输入"]),
    ("shurufa", &["输入法"]),
    ("zhongwen", &["中文"]),
    ("yingwen", &["英文"]),
    // Expanded modern technical, OS, IME, and daily phrases
    ("shuangpin", &["双拼"]),
    ("mohuyin", &["模糊音"]),
    ("xuniji", &["虚拟机"]),
    ("qidong", &["启动"]),
    ("kaifazhe", &["开发者"]),
    ("neicun", &["内存"]),
    ("wangka", &["网卡"]),
    ("shujuku", &["数据库"]),
    ("rengongzhineng", &["人工智能"]),
    ("jisuanji", &["计算机"]),
    ("ziti", &["字体"]),
    ("bingfa", &["并发"]),
    ("xiancheng", &["线程"]),
    ("jincheng", &["进程"]),
    ("xinhao", &["信号"]),
    ("pinyin", &["拼音"]),
    ("quanpin", &["全拼"]),
    ("jianpin", &["简拼"]),
    ("ciku", &["词库"]),
    ("houxuan", &["候选"]),
    ("bianyi", &["编译"]),
    ("bianyiqi", &["编译器"]),
    ("diaoshi", &["调试"]),
    ("ceshi", &["测试"]),
    ("shengji", &["升级"]),
    ("huancun", &["缓存"]),
    ("cipan", &["磁盘"]),
    ("yingpan", &["硬盘"]),
    ("fenqu", &["分区"]),
    ("wenjianxitong", &["文件系统"]),
    ("shebei", &["设备"]),
    ("xieyi", &["协议"]),
    ("duankou", &["端口"]),
    ("yuming", &["域名"]),
    ("zhengshu", &["证书"]),
    ("quanxian", &["权限"]),
    ("yonghu", &["用户"]),
    ("guanliyuan", &["管理员"]),
    ("rizhi", &["日志"]),
    ("xingneng", &["性能"]),
    ("youhua", &["优化"]),
    ("jiaoben", &["脚本"]),
    ("mingling", &["命令"]),
    ("minglinghang", &["命令行"]),
    ("tuxing", &["图形"]),
    ("xuanran", &["渲染"]),
    ("fenbianlv", &["分辨率"]),
    ("shiliang", &["矢量"]),
    ("duohe", &["多核"]),
    ("diaodu", &["调度"]),
    ("huchisuo", &["互斥锁"]),
    ("zixuansuo", &["自旋锁"]),
    ("guandao", &["管道"]),
    ("taojiezi", &["套接字"]),
    ("rongqi", &["容器"]),
    ("shahe", &["沙盒"]),
    ("jingxiang", &["镜像"]),
    ("yindao", &["引导"]),
    ("kaiguan", &["开关"]),
    ("baocun", &["保存"]),
    ("dakai", &["打开"]),
    ("guanbi", &["关闭"]),
    ("fuzhi", &["复制"]),
    ("zhantie", &["粘贴"]),
    ("chexiao", &["撤销"]),
    ("chazhao", &["查找"]),
    ("tihuan", &["替换"]),
    ("biaoge", &["表格"]),
    ("yanshi", &["演示"]),
    ("youjian", &["邮件"]),
    ("lianxiren", &["联系人"]),
    ("shengyin", &["声音"]),
    ("erji", &["耳机"]),
    ("shexiangtou", &["摄像头"]),
    ("maikefeng", &["麦克风"]),
    ("dayinji", &["打印机"]),
    ("youxi", &["游戏"]),
    ("xinwen", &["新闻"]),
    ("zhifu", &["支付"]),
    ("ditu", &["地图"]),
    ("daohang", &["导航"]),
    ("fanyi", &["翻译"]),
    ("jisuanqi", &["计算器"]),
    ("naozhong", &["闹钟"]),
    ("beiwanglu", &["备忘录"]),
    ("yuyin", &["语音"]),
    ("moxing", &["模型"]),
    ("suanfa", &["算法"]),
    ("jiagou", &["架构"]),
    ("jiekou", &["接口"]),
    ("mokuai", &["模块"]),
    ("chajian", &["插件"]),
    ("banben", &["版本"]),
    ("fabu", &["发布"]),
    ("bushu", &["部署"]),
    ("jiankong", &["监控"]),
    ("fenbushi", &["分布式"]),
    ("shangyong", &["商用"]),
    // v74 IME Pro everyday & desktop workflow multi-syllable phrases
    ("xiezuo", &["写作"]),
    ("jieping", &["截屏", "接屏"]),
    ("dayin", &["打印"]),
    ("biaoqing", &["表情"]),
    ("yinxiao", &["音效"]),
    ("luyin", &["录音"]),
    ("luping", &["录屏"]),
    ("weimeng", &["威梦"]),
    ("kaixin", &["开心"]),
    ("haochi", &["好吃"]),
    ("meili", &["美丽"]),
    ("jiayou", &["加油"]),
    ("xiuxi", &["休息"]),
    ("chifan", &["吃饭"]),
    ("shuijiao", &["睡觉"]),
    ("dushu", &["读书"]),
    ("yundong", &["运动"]),
    ("lvxing", &["旅行"]),
    ("dianying", &["电影"]),
    ("kafei", &["咖啡"]),
    ("naicha", &["奶茶"]),
    ("dianhua", &["电话"]),
    ("duanxin", &["短信"]),
    ("xiangji", &["相机"]),
    ("tuku", &["图库"]),
    ("wenzhang", &["文章"]),
    ("biji", &["笔记"]),
    ("riji", &["日记"]),
    ("huiyi", &["会议"]),
    ("xiaolv", &["效率"]),
    ("shenghuo", &["生活"]),
    ("jiating", &["家庭"]),
    ("xuexiao", &["学校"]),
    ("laoshi", &["老师"]),
    ("tongxue", &["同学"]),
    ("tongshi", &["同事"]),
    ("chengshi", &["城市"]),
    ("gongyuan", &["公园"]),
    ("yiyuan", &["医院"]),
    ("yinhang", &["银行"]),
    ("chaoshi", &["超市"]),
    ("canting", &["餐厅"]),
    ("feiji", &["飞机"]),
    ("gaotie", &["高铁"]),
    ("ditie", &["地铁"]),
    ("qiche", &["汽车"]),
    ("zixingche", &["自行车"]),
    ("tixing", &["提醒"]),
    ("shouye", &["首页"]),
    ("lishi", &["历史"]),
    ("shoucang", &["收藏"]),
    ("biaoqian", &["标签"]),
    ("quxiao", &["取消"]),
    ("queding", &["确定"]),
    ("xiayibu", &["下一步"]),
    ("shangyibu", &["上一步"]),
    ("yinpinbofang", &["音频播放"]),
    ("xiaohe", &["小鹤"]),
    ("biaodian", &["标点"]),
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

fn parse_dict_str(text: &str) -> BTreeMap<String, Vec<String>> {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((raw_key, raw_vals)) = line.split_once('=') else {
            continue;
        };
        let mut key = String::new();
        for b in raw_key.trim().bytes() {
            let lb = b.to_ascii_lowercase();
            if lb.is_ascii_lowercase() {
                key.push(lb as char);
            }
        }
        if key.is_empty() || key.len() > 48 {
            continue;
        }
        let entry = map.entry(key).or_default();
        for val in raw_vals.split(',') {
            let w = val.trim();
            if !w.is_empty() && !entry.iter().any(|existing| existing == w) {
                entry.push(String::from(w));
            }
        }
    }
    map.retain(|_, v| !v.is_empty());
    map
}

fn parse_user_freq_str(text: &str) -> Vec<(String, u32)> {
    let mut out: Vec<(String, u32)> = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((word, cnt_str)) = line.rsplit_once('=') else {
            continue;
        };
        let w = word.trim();
        if w.is_empty() {
            continue;
        }
        let Ok(cnt) = cnt_str.trim().parse::<u32>() else {
            continue;
        };
        if cnt == 0 {
            continue;
        }
        if let Some(existing) = out.iter_mut().find(|(k, _)| k == w) {
            existing.1 = existing.1.max(cnt);
        } else {
            out.push((String::from(w), cnt));
        }
    }
    out.sort_by(|a, b| b.1.cmp(&a.1));
    out.truncate(MAX_USER_FREQ_ENTRIES);
    out
}

fn format_user_freq(entries: &[(String, u32)]) -> String {
    let mut sorted = entries.to_vec();
    sorted.sort_by(|a, b| b.1.cmp(&a.1));
    sorted.truncate(MAX_USER_FREQ_ENTRIES);
    let mut out = String::new();
    for (word, cnt) in sorted {
        if cnt > 0 && !word.is_empty() {
            out.push_str(&format!("{}={}\n", word, cnt));
        }
    }
    out
}

fn bump_freq_vec(vec: &mut Vec<(String, u32)>, word: &str, delta: u32) {
    if let Some(entry) = vec.iter_mut().find(|(k, _)| k == word) {
        entry.1 = entry.1.saturating_add(delta);
        return;
    }
    if vec.len() >= MAX_USER_FREQ_ENTRIES {
        if let Some((min_idx, _)) = vec.iter().enumerate().min_by_key(|(_, (_, c))| *c) {
            vec.remove(min_idx);
        }
    }
    vec.push((String::from(word), delta));
}

fn merge_freq_vec(dst: &mut Vec<(String, u32)>, src: &[(String, u32)]) {
    for (word, cnt) in src {
        if let Some(entry) = dst.iter_mut().find(|(k, _)| k == word) {
            entry.1 = entry.1.max(*cnt);
        } else {
            dst.push((word.clone(), *cnt));
        }
    }
    dst.sort_by(|a, b| b.1.cmp(&a.1));
    dst.truncate(MAX_USER_FREQ_ENTRIES);
}

fn save_freq_entries_to_disk(entries: &[(String, u32)]) -> bool {
    if !crate::fs::is_disk_mounted() || crate::fs::is_disk_readonly() {
        return false;
    }
    if !crate::fs::is_dir("disk/ime") {
        let _ = crate::fs::mkdir("disk/ime");
    }
    let payload = format_user_freq(entries);
    crate::fs::write("disk/ime/user_freq.cfg", payload.as_bytes()).is_ok()
}

fn is_valid_final(f: &str) -> bool {
    matches!(
        f,
        "a" | "o"
            | "e"
            | "i"
            | "u"
            | "v"
            | "ai"
            | "ei"
            | "ui"
            | "ao"
            | "ou"
            | "iu"
            | "ie"
            | "ue"
            | "ve"
            | "er"
            | "an"
            | "en"
            | "in"
            | "un"
            | "vn"
            | "ang"
            | "eng"
            | "ing"
            | "ong"
            | "ia"
            | "iao"
            | "ian"
            | "iang"
            | "iong"
            | "ua"
            | "uo"
            | "uai"
            | "uan"
            | "uang"
    )
}

fn split_initial_final(syl: &str) -> (&str, &str) {
    if let Some(rest) = syl.strip_prefix("zh") {
        ("zh", rest)
    } else if let Some(rest) = syl.strip_prefix("ch") {
        ("ch", rest)
    } else if let Some(rest) = syl.strip_prefix("sh") {
        ("sh", rest)
    } else if let Some(first) = syl.as_bytes().first().copied() {
        if matches!(
            first,
            b'b' | b'p'
                | b'm'
                | b'f'
                | b'd'
                | b't'
                | b'n'
                | b'l'
                | b'g'
                | b'k'
                | b'h'
                | b'j'
                | b'q'
                | b'x'
                | b'r'
                | b'z'
                | b'c'
                | b's'
                | b'y'
                | b'w'
        ) {
            (&syl[..1], &syl[1..])
        } else {
            ("", syl)
        }
    } else {
        ("", "")
    }
}

fn is_pinyin_syllable_shape(sub: &str) -> bool {
    if sub.is_empty() || sub.len() > 6 || !sub.is_ascii() {
        return false;
    }
    let (_, fin) = split_initial_final(sub);
    !fin.is_empty() && is_valid_final(fin)
}

/// Canonicalizes one Pinyin syllable under Fuzzy Pinyin rules:
/// `zh<->z`, `ch<->c`, `sh<->s`, `l<->n`, `in<->ing`, `en<->eng`, `an<->ang`.
fn fuzzy_canonical_syllable(syl: &str) -> String {
    let (init, fin) = split_initial_final(syl);
    let norm_init = match init {
        "zh" => "z",
        "ch" => "c",
        "sh" => "s",
        "l" => "n",
        other => other,
    };
    let norm_fin = match fin {
        "ing" => "in",
        "eng" => "en",
        "ang" => "an",
        other => other,
    };
    let mut out = String::with_capacity(norm_init.len() + norm_fin.len());
    out.push_str(norm_init);
    out.push_str(norm_fin);
    out
}

/// Segments a continuous Pinyin string into syllables and canonicalizes each syllable for fuzzy matching.
fn fuzzy_canonical_str(s: &str) -> String {
    let n = s.len();
    if n == 0 || !s.is_ascii() {
        return String::from(s);
    }
    if n > 48 {
        return fuzzy_canonical_syllable(s);
    }
    // DP minimizing (unmatched_chars, syllable_count) while tracking best split
    let mut dp: Vec<(usize, usize, usize, bool)> = alloc::vec![(usize::MAX, usize::MAX, 0, false); n + 1];
    dp[0] = (0, 0, 0, false);

    for i in 0..n {
        let (unm, syls, _, _) = dp[i];
        if unm == usize::MAX {
            continue;
        }
        let max_len = (n - i).min(6);
        for len in 1..=max_len {
            let sub = &s[i..i + len];
            if is_pinyin_syllable_shape(sub) {
                let cand = (unm, syls + 1);
                let cur = (dp[i + len].0, dp[i + len].1);
                if cand < cur {
                    dp[i + len] = (cand.0, cand.1, i, true);
                }
            }
        }
        // Fallback single-byte advance for incomplete prefix tails (e.g., "zh", "qidon")
        let fb = (unm + 1, syls + 1);
        let cur = (dp[i + 1].0, dp[i + 1].1);
        if fb < cur {
            dp[i + 1] = (fb.0, fb.1, i, false);
        }
    }

    let mut spans: Vec<(&str, bool)> = Vec::new();
    let mut pos = n;
    while pos > 0 {
        let (_, _, prev, is_syl) = dp[pos];
        spans.push((&s[prev..pos], is_syl));
        pos = prev;
    }
    spans.reverse();

    let mut out = String::with_capacity(n);
    let mut i = 0usize;
    while i < spans.len() {
        if spans[i].1 {
            out.push_str(&fuzzy_canonical_syllable(spans[i].0));
            i += 1;
        } else {
            let mut raw = String::new();
            while i < spans.len() && !spans[i].1 {
                raw.push_str(spans[i].0);
                i += 1;
            }
            out.push_str(&fuzzy_canonical_syllable(&raw));
        }
    }
    out
}

/// Decodes one 2-key Ziranma Shuangpin (自然码双拼) syllable into standard full Pinyin.
fn decode_shuangpin_pair(c0: u8, c1: u8) -> String {
    let a = c0.to_ascii_lowercase();
    let b = c1.to_ascii_lowercase();

    // Zero-initial (零声母) syllables in Ziranma Shuangpin
    if matches!(a, b'a' | b'e' | b'o') {
        let zero = match (a, b) {
            (b'a', b'a') => Some("a"),
            (b'a', b'i') | (b'a', b'd') => Some("ai"),
            (b'a', b'n') | (b'a', b'j') => Some("an"),
            (b'a', b'h') => Some("ang"),
            (b'a', b'o') | (b'a', b'c') => Some("ao"),
            (b'e', b'e') => Some("e"),
            (b'e', b'i') | (b'e', b'w') => Some("ei"),
            (b'e', b'n') | (b'e', b'f') => Some("en"),
            (b'e', b'g') => Some("eng"),
            (b'e', b'r') => Some("er"),
            (b'o', b'o') => Some("o"),
            (b'o', b'u') | (b'o', b'z') => Some("ou"),
            _ => None,
        };
        if let Some(s) = zero {
            return String::from(s);
        }
        let mut raw = String::with_capacity(2);
        raw.push(a as char);
        raw.push(b as char);
        return raw;
    }

    let mut init_buf = [0u8; 2];
    let init: &str = match a {
        b'u' => "sh",
        b'i' => "ch",
        b'v' => "zh",
        _ => {
            init_buf[0] = a;
            core::str::from_utf8(&init_buf[..1]).unwrap_or("")
        }
    };

    let mut fin_buf = [0u8; 1];
    let fin: &str = match b {
        b'a' => "a",
        b'e' => "e",
        b'i' => "i",
        b'u' => "u",
        b'q' => "iu",
        b'w' => "ei",
        b'r' => "uan",
        b't' => "ue",
        b'y' => "un",
        b'o' => {
            if matches!(init, "b" | "p" | "m" | "f" | "w" | "y") {
                "o"
            } else {
                "uo"
            }
        }
        b'p' => "ie",
        b's' => {
            if matches!(init, "j" | "q" | "x") {
                "iong"
            } else {
                "ong"
            }
        }
        b'd' => "ai",
        b'f' => "en",
        b'g' => "eng",
        b'h' => "ang",
        b'j' => "an",
        b'k' => {
            if matches!(init, "g" | "k" | "h" | "zh" | "ch" | "sh") {
                "uai"
            } else {
                "ing"
            }
        }
        b'l' => {
            if matches!(init, "g" | "k" | "h" | "zh" | "ch" | "sh") {
                "uang"
            } else {
                "iang"
            }
        }
        b'z' => "ou",
        b'x' => {
            if matches!(init, "g" | "k" | "h" | "zh" | "ch" | "sh") {
                "ua"
            } else {
                "ia"
            }
        }
        b'c' => "ao",
        b'v' => {
            if matches!(init, "l" | "n") {
                "v"
            } else {
                "ui"
            }
        }
        b'b' => "in",
        b'n' => "iao",
        b'm' => "ian",
        _ => {
            fin_buf[0] = b;
            core::str::from_utf8(&fin_buf[..1]).unwrap_or("")
        }
    };

    let mut out = String::with_capacity(init.len() + fin.len());
    out.push_str(init);
    out.push_str(fin);
    out
}

/// Loads external disk phrase dictionary `/disk/ime/pinyin.dict` (lines `pinyin=词1,词2,...`)
/// into the global IME overlay map, returning the number of loaded dictionary keys.
#[allow(dead_code)]
pub fn load_disk_dict() -> usize {
    let text = crate::fs::read_to_string("disk/ime/pinyin.dict")
        .or_else(|| crate::fs::read_to_string("ime/pinyin.dict"));
    let Some(content) = text else {
        return 0;
    };
    let parsed = parse_dict_str(&content);
    let count = parsed.len();
    let mut g = ImeGuard::acquire(&DISK_DICT);
    *g.inner_mut() = Some(parsed);
    count
}

/// Returns total phrase dictionary entry count (built-in + loaded external disk dictionary).
#[allow(dead_code)]
pub fn dict_entry_count() -> usize {
    let disk_count = {
        let mut g = ImeGuard::acquire(&DISK_DICT);
        g.inner_mut().as_ref().map_or(0, |m| m.len())
    };
    PHRASE_DICT.len() + disk_count
}

/// Persists global learned user word frequencies to `disk/ime/user_freq.cfg`.
/// Returns `false` gracefully if disk is unmounted or read-only.
#[allow(dead_code)]
pub fn save_user_freq() -> bool {
    let snapshot = {
        let mut g = ImeGuard::acquire(&GLOBAL_USER_FREQ);
        g.inner_mut().clone().unwrap_or_default()
    };
    save_freq_entries_to_disk(&snapshot)
}

/// Loads persisted user word frequencies from `disk/ime/user_freq.cfg` into the global IME cache.
fn normalize_pinyin_key(raw: &str) -> String {
    let mut key = String::with_capacity(raw.len());
    for b in raw.trim().bytes() {
        let lb = b.to_ascii_lowercase();
        if lb.is_ascii_lowercase() {
            key.push(lb as char);
        }
    }
    key
}

fn parse_user_phrase_dict_str(text: &str) -> Vec<(String, String, u32)> {
    let mut out: Vec<(String, String, u32)> = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((raw_py, raw_val)) = line.split_once('=') else {
            continue;
        };
        let py = normalize_pinyin_key(raw_py);
        if py.is_empty() || py.len() > 48 {
            continue;
        }
        let (hanzi_raw, freq) = match raw_val.rsplit_once(':') {
            Some((h, f_str)) => match f_str.trim().parse::<u32>() {
                Ok(f) if f > 0 => (h.trim(), f),
                _ => (raw_val.trim(), 1),
            },
            None => (raw_val.trim(), 1),
        };
        if hanzi_raw.is_empty() {
            continue;
        }
        if let Some(existing) = out
            .iter_mut()
            .find(|(k, h, _)| k == &py && h == hanzi_raw)
        {
            existing.2 = existing.2.max(freq);
        } else {
            out.push((py, String::from(hanzi_raw), freq));
        }
    }
    out.sort_by(|a, b| b.2.cmp(&a.2));
    out.truncate(MAX_USER_PHRASE_ENTRIES);
    out
}

fn format_user_phrase_dict(entries: &[(String, String, u32)]) -> String {
    let mut sorted = entries.to_vec();
    sorted.sort_by(|a, b| b.2.cmp(&a.2));
    sorted.truncate(MAX_USER_PHRASE_ENTRIES);
    let mut out = String::new();
    for (py, hanzi, freq) in sorted {
        if freq > 0 && !py.is_empty() && !hanzi.is_empty() {
            out.push_str(&format!("{}={}:{}\n", py, hanzi, freq));
        }
    }
    out
}

fn upsert_user_phrase_vec(
    vec: &mut Vec<(String, String, u32)>,
    pinyin: &str,
    hanzi: &str,
    delta: u32,
) {
    if let Some(entry) = vec
        .iter_mut()
        .find(|(k, h, _)| k == pinyin && h == hanzi)
    {
        entry.2 = entry.2.saturating_add(delta.max(1));
        return;
    }
    if vec.len() >= MAX_USER_PHRASE_ENTRIES {
        if let Some((min_idx, _)) = vec.iter().enumerate().min_by_key(|(_, (_, _, c))| *c) {
            vec.remove(min_idx);
        }
    }
    vec.push((String::from(pinyin), String::from(hanzi), delta.max(1)));
}

fn merge_user_phrase_vec(
    dst: &mut Vec<(String, String, u32)>,
    src: &[(String, String, u32)],
) {
    for (py, hz, cnt) in src {
        if let Some(entry) = dst.iter_mut().find(|(k, h, _)| k == py && h == hz) {
            entry.2 = entry.2.max(*cnt);
        } else {
            dst.push((py.clone(), hz.clone(), *cnt));
        }
    }
    dst.sort_by(|a, b| b.2.cmp(&a.2));
    dst.truncate(MAX_USER_PHRASE_ENTRIES);
}

fn save_user_phrases_to_disk(entries: &[(String, String, u32)]) -> bool {
    if !crate::fs::is_disk_mounted() || crate::fs::is_disk_readonly() {
        return false;
    }
    let payload = format_user_phrase_dict(entries);
    crate::fs::write(USER_PHRASE_DICT_PATH, payload.as_bytes()).is_ok()
}

fn ensure_global_user_dict_loaded() {
    if USER_DICT_LOADED.load(Ordering::Acquire) {
        return;
    }
    if !crate::fs::is_disk_mounted() {
        return;
    }
    USER_DICT_LOADED.store(true, Ordering::Release);
    let _ = load_user_dict();
}

/// Learns a `(pinyin, hanzi)` phrase into the global frequency-adaptive user dictionary
/// and persists safely to `/disk/ime_user.dict` when disk storage is mounted and writable.
#[allow(dead_code)]
pub fn learn_phrase(pinyin: &str, hanzi: &str) -> bool {
    let py = normalize_pinyin_key(pinyin);
    let hz = hanzi.trim();
    if py.is_empty() || py.len() > 48 || hz.is_empty() {
        return false;
    }
    let snapshot = {
        let mut g = ImeGuard::acquire(&GLOBAL_USER_PHRASES);
        let vec = g.inner_mut().get_or_insert_with(Vec::new);
        upsert_user_phrase_vec(vec, &py, hz, 1);
        vec.clone()
    };
    {
        let mut fg = ImeGuard::acquire(&GLOBAL_USER_FREQ);
        let fvec = fg.inner_mut().get_or_insert_with(Vec::new);
        bump_freq_vec(fvec, hz, 1);
    }
    let _ = save_user_phrases_to_disk(&snapshot);
    true
}

/// Loads persisted user phrase mappings from `/disk/ime_user.dict` into the global IME cache.
#[allow(dead_code)]
pub fn load_user_dict() -> usize {
    let Some(content) = crate::fs::read_to_string(USER_PHRASE_DICT_PATH) else {
        return 0;
    };
    let parsed = parse_user_phrase_dict_str(&content);
    let count = parsed.len();
    let mut g = ImeGuard::acquire(&GLOBAL_USER_PHRASES);
    let dst = g.inner_mut().get_or_insert_with(Vec::new);
    merge_user_phrase_vec(dst, &parsed);
    USER_DICT_LOADED.store(true, Ordering::Release);
    count
}

/// Persists global learned user phrase mappings to `/disk/ime_user.dict`.
#[allow(dead_code)]
pub fn save_user_dict() -> bool {
    let snapshot = {
        let mut g = ImeGuard::acquire(&GLOBAL_USER_PHRASES);
        g.inner_mut().clone().unwrap_or_default()
    };
    save_user_phrases_to_disk(&snapshot)
}

#[allow(dead_code)]
pub fn load_user_freq() -> usize {
    let Some(content) = crate::fs::read_to_string("disk/ime/user_freq.cfg") else {
        return 0;
    };
    let parsed = parse_user_freq_str(&content);
    let count = parsed.len();
    let mut g = ImeGuard::acquire(&GLOBAL_USER_FREQ);
    let dst = g.inner_mut().get_or_insert_with(Vec::new);
    merge_freq_vec(dst, &parsed);
    count
}

/// Runs comprehensive IME self-tests covering full Pinyin, Xiaohe Shuangpin, Fuzzy Pinyin,
/// user frequency learning boost, disk-dict/freq parser round-trips, and multi-page pagination.
#[allow(dead_code)]
pub fn ime_selftest() -> bool {
    PinyinIme::ime_selftest()
}

/// Runs the v74.0.0 IME Pro self-test covering multi-syllable phrase & sentence lookup,
/// frequency-adaptive user dictionary learning + `/disk/ime_user.dict` codec, Xiaohe Shuangpin
/// decoding, smart CJK punctuation pairing, and full regression verification of `ime_selftest`.
#[allow(dead_code)]
pub fn ime_v74_pro_selftest() -> bool {
    PinyinIme::ime_v74_pro_selftest()
}

/// Global Chinese Pinyin IME state shared across all apps and the Touch Virtual Keyboard.
pub struct PinyinIme {
    enabled: bool,
    buf: String,
    page: usize,
    user_freq: Vec<(String, u32)>,
    user_phrases: Vec<(String, String, u32)>,
    shuangpin: bool,
    fuzzy: bool,
    smart_punct: bool,
    double_quote_open: bool,
    single_quote_open: bool,
    sync_global_freq: bool,
}

impl PinyinIme {
    pub const fn new() -> Self {
        Self {
            enabled: false,
            buf: String::new(),
            page: 0,
            user_freq: Vec::new(),
            user_phrases: Vec::new(),
            shuangpin: false,
            fuzzy: false,
            smart_punct: true,
            double_quote_open: false,
            single_quote_open: false,
            sync_global_freq: true,
        }
    }

    #[allow(dead_code)]
    const fn new_isolated() -> Self {
        Self {
            enabled: true,
            buf: String::new(),
            page: 0,
            user_freq: Vec::new(),
            user_phrases: Vec::new(),
            shuangpin: false,
            fuzzy: false,
            smart_punct: true,
            double_quote_open: false,
            single_quote_open: false,
            sync_global_freq: false,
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
            self.double_quote_open = false;
            self.single_quote_open = false;
        }
        crate::serial_println!("[wmos] ime enabled={}", self.enabled);
    }

    pub fn toggle(&mut self) -> bool {
        let next = !self.enabled;
        self.set_enabled(next);
        next
    }

    #[allow(dead_code)]
    pub fn set_shuangpin(&mut self, on: bool) {
        self.shuangpin = on;
        self.page = 0;
    }

    #[allow(dead_code)]
    pub fn is_shuangpin(&self) -> bool {
        self.shuangpin
    }

    #[allow(dead_code)]
    pub fn set_fuzzy(&mut self, on: bool) {
        self.fuzzy = on;
        self.page = 0;
    }

    #[allow(dead_code)]
    pub fn is_fuzzy(&self) -> bool {
        self.fuzzy
    }

    /// Toggles smart CJK punctuation pairing in Chinese input mode and returns the new state.
    #[allow(dead_code)]
    pub fn toggle_smart_punct(&mut self) -> bool {
        self.smart_punct = !self.smart_punct;
        self.double_quote_open = false;
        self.single_quote_open = false;
        self.smart_punct
    }

    #[allow(dead_code)]
    pub fn set_smart_punct(&mut self, on: bool) {
        self.smart_punct = on;
        if !on {
            self.double_quote_open = false;
            self.single_quote_open = false;
        }
    }

    #[allow(dead_code)]
    pub fn is_smart_punct(&self) -> bool {
        self.smart_punct
    }

    /// Converts an ASCII punctuation byte into paired full-width CJK punctuation when Chinese
    /// IME mode and smart punctuation are active. Alternates `"` -> `“` / `”` and `'` -> `‘` / `’`.
    #[allow(dead_code)]
    pub fn convert_punct(&mut self, ascii: u8) -> Option<&'static str> {
        if !self.enabled || !self.smart_punct {
            return None;
        }
        match ascii {
            b'"' => {
                if self.double_quote_open {
                    self.double_quote_open = false;
                    Some("\u{201D}") // ”
                } else {
                    self.double_quote_open = true;
                    Some("\u{201C}") // “
                }
            }
            b'\'' => {
                if self.single_quote_open {
                    self.single_quote_open = false;
                    Some("\u{2019}") // ’
                } else {
                    self.single_quote_open = true;
                    Some("\u{2018}") // ‘
                }
            }
            b'(' => Some("（"),
            b')' => Some("）"),
            b'<' => Some("《"),
            b'>' => Some("》"),
            b',' => Some("，"),
            b'.' => Some("。"),
            b'?' => Some("？"),
            b'!' => Some("！"),
            b';' => Some("；"),
            b':' => Some("："),
            b'[' => Some("【"),
            b']' => Some("】"),
            b'\\' => Some("、"),
            _ => None,
        }
    }

    /// Learns a `(pinyin, hanzi)` phrase into the frequency-adaptive user dictionary so it ranks
    /// first on subsequent queries, persisting safely to `/disk/ime_user.dict` when mounted.
    #[allow(dead_code)]
    pub fn learn_phrase(&mut self, pinyin: &str, hanzi: &str) -> bool {
        let py = normalize_pinyin_key(pinyin);
        let hz = hanzi.trim();
        if py.is_empty() || py.len() > 48 || hz.is_empty() {
            return false;
        }
        upsert_user_phrase_vec(&mut self.user_phrases, &py, hz, 1);
        bump_freq_vec(&mut self.user_freq, hz, 1);
        if self.sync_global_freq {
            let snapshot = {
                let mut g = ImeGuard::acquire(&GLOBAL_USER_PHRASES);
                let global = g.inner_mut().get_or_insert_with(Vec::new);
                upsert_user_phrase_vec(global, &py, hz, 1);
                merge_user_phrase_vec(global, &self.user_phrases);
                global.clone()
            };
            {
                let mut fg = ImeGuard::acquire(&GLOBAL_USER_FREQ);
                let fglobal = fg.inner_mut().get_or_insert_with(Vec::new);
                bump_freq_vec(fglobal, hz, 1);
            }
            let _ = save_user_phrases_to_disk(&snapshot);
        }
        true
    }

    /// Loads persisted `/disk/ime_user.dict` phrase mappings into this IME instance safely.
    #[allow(dead_code)]
    pub fn load_user_dict(&mut self) -> usize {
        let Some(content) = crate::fs::read_to_string(USER_PHRASE_DICT_PATH) else {
            return 0;
        };
        let parsed = parse_user_phrase_dict_str(&content);
        let count = parsed.len();
        merge_user_phrase_vec(&mut self.user_phrases, &parsed);
        if self.sync_global_freq {
            let mut g = ImeGuard::acquire(&GLOBAL_USER_PHRASES);
            let global = g.inner_mut().get_or_insert_with(Vec::new);
            merge_user_phrase_vec(global, &parsed);
            USER_DICT_LOADED.store(true, Ordering::Release);
        }
        count
    }

    /// Persists learned phrase mappings from this IME instance to `/disk/ime_user.dict`.
    #[allow(dead_code)]
    pub fn save_user_dict(&self) -> bool {
        let merged = if self.sync_global_freq {
            let mut g = ImeGuard::acquire(&GLOBAL_USER_PHRASES);
            let global = g.inner_mut().get_or_insert_with(Vec::new);
            merge_user_phrase_vec(global, &self.user_phrases);
            global.clone()
        } else {
            self.user_phrases.clone()
        };
        save_user_phrases_to_disk(&merged)
    }

    /// Expands a Xiaohe Shuangpin (小鹤双拼) input sequence into standard full Pinyin syllables.
    #[allow(dead_code)]
    pub fn decode_shuangpin(input: &str) -> String {
        let bytes = input.as_bytes();
        let mut out = String::with_capacity(bytes.len() * 2);
        let mut i = 0usize;
        while i + 1 < bytes.len() {
            out.push_str(&decode_shuangpin_pair(bytes[i], bytes[i + 1]));
            i += 2;
        }
        if i < bytes.len() {
            match bytes[i].to_ascii_lowercase() {
                b'u' => out.push_str("sh"),
                b'i' => out.push_str("ch"),
                b'v' => out.push_str("zh"),
                other => out.push(other as char),
            }
        }
        out
    }

    #[allow(dead_code)]
    pub fn load_disk_dict() -> usize {
        load_disk_dict()
    }

    #[allow(dead_code)]
    pub fn dict_entry_count() -> usize {
        dict_entry_count()
    }

    #[allow(dead_code)]
    pub fn save_user_freq(&self) -> bool {
        let mut merged = if self.sync_global_freq {
            let mut g = ImeGuard::acquire(&GLOBAL_USER_FREQ);
            let global = g.inner_mut().get_or_insert_with(Vec::new);
            merge_freq_vec(global, &self.user_freq);
            global.clone()
        } else {
            self.user_freq.clone()
        };
        merged.sort_by(|a, b| b.1.cmp(&a.1));
        save_freq_entries_to_disk(&merged)
    }

    #[allow(dead_code)]
    pub fn load_user_freq(&mut self) -> usize {
        let Some(content) = crate::fs::read_to_string("disk/ime/user_freq.cfg") else {
            return 0;
        };
        let parsed = parse_user_freq_str(&content);
        let count = parsed.len();
        merge_freq_vec(&mut self.user_freq, &parsed);
        if self.sync_global_freq {
            let mut g = ImeGuard::acquire(&GLOBAL_USER_FREQ);
            let global = g.inner_mut().get_or_insert_with(Vec::new);
            merge_freq_vec(global, &parsed);
        }
        count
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
        if !self.enabled || !b.is_ascii_lowercase() || self.buf.len() >= 32 {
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

    #[allow(dead_code)]
    pub fn page_index(&self) -> usize {
        self.page
    }

    #[allow(dead_code)]
    pub fn total_pages(&self) -> usize {
        let total = self.all_candidates().len();
        if total == 0 {
            0
        } else {
            (total + DEFAULT_PAGE_SIZE - 1) / DEFAULT_PAGE_SIZE
        }
    }

    pub fn next_page(&mut self, page_size: usize) -> bool {
        let total = self.all_candidates().len();
        if page_size > 0 && (self.page + 1) * page_size < total {
            self.page += 1;
            true
        } else {
            false
        }
    }

    pub fn prev_page(&mut self) -> bool {
        if self.page > 0 {
            self.page -= 1;
            true
        } else {
            false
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

    fn collect_fuzzy_syllable_chars(q: &str, out: &mut Vec<String>) {
        let q_canon = fuzzy_canonical_syllable(q);
        for table in [
            &SYLLABLE_DICT[..],
            &SYLLABLE_DICT_TAIL[..],
            &SYLLABLE_DICT_YZ[..],
            &SYLLABLE_DICT_Z2[..],
        ] {
            for &(k, chars) in table {
                if k != q && fuzzy_canonical_syllable(k) == q_canon {
                    for ch in chars.chars() {
                        let mut s = String::new();
                        s.push(ch);
                        if !out.iter().any(|x| x == &s) && out.len() < MAX_CANDIDATES {
                            out.push(s);
                        }
                    }
                }
            }
        }
    }

    fn lookup_first_fuzzy_syllable_char(sub: &str) -> Option<char> {
        let canon = fuzzy_canonical_syllable(sub);
        for table in [
            &SYLLABLE_DICT[..],
            &SYLLABLE_DICT_TAIL[..],
            &SYLLABLE_DICT_YZ[..],
            &SYLLABLE_DICT_Z2[..],
        ] {
            for &(k, chars) in table {
                if fuzzy_canonical_syllable(k) == canon {
                    if let Some(ch) = chars.chars().next() {
                        return Some(ch);
                    }
                }
            }
        }
        None
    }

    /// Dynamic-programming multi-syllable continuous sentence segmenter (e.g., `woshizhongguoren` -> `我是中国人`).
    fn segment_sentence(q: &str, fuzzy: bool) -> Option<String> {
        let n = q.len();
        if n < 3 || n > 48 || !q.is_ascii() {
            return None;
        }
        let disk_matches: Vec<(String, String)> = {
            let mut g = ImeGuard::acquire(&DISK_DICT);
            match g.inner_mut().as_ref() {
                Some(map) => map
                    .iter()
                    .filter_map(|(k, vals)| {
                        if q.contains(k.as_str()) {
                            vals.first().map(|w| (k.clone(), w.clone()))
                        } else {
                            None
                        }
                    })
                    .collect(),
                None => Vec::new(),
            }
        };

        let mut dp: Vec<Option<(u32, String)>> = alloc::vec![None; n + 1];
        dp[0] = Some((0, String::new()));

        for i in 0..n {
            let Some((base_cost, ref base_str)) = dp[i].clone() else {
                continue;
            };
            let rem = &q[i..];
            // 1a. Try external disk dictionary phrases first
            for (pk, word) in &disk_matches {
                if rem.starts_with(pk.as_str()) {
                    let end = i + pk.len();
                    let new_cost = base_cost + 5;
                    let better = dp[end].as_ref().map_or(true, |(c, _)| new_cost < *c);
                    if better {
                        let mut s = base_str.clone();
                        s.push_str(word);
                        dp[end] = Some((new_cost, s));
                    }
                }
            }
            // 1b. Try matching built-in multi-character phrases (lowest cost -> preferred over isolated chars)
            for &(pk, phrases) in PHRASE_DICT.iter() {
                if rem.starts_with(pk) {
                    let end = i + pk.len();
                    let new_cost = base_cost + 6;
                    let better = dp[end].as_ref().map_or(true, |(c, _)| new_cost < *c);
                    if better {
                        let mut s = base_str.clone();
                        s.push_str(phrases[0]);
                        dp[end] = Some((new_cost, s));
                    }
                }
            }
            // 2. Try matching standard Pinyin syllables (length 1..=6)
            let max_syl = rem.len().min(6);
            for slen in 1..=max_syl {
                let sub = &rem[..slen];
                if let Some(chars) = Self::lookup_syllable(sub) {
                    if let Some(ch) = chars.chars().next() {
                        let end = i + slen;
                        let new_cost = base_cost + 11 - (slen.min(4) as u32);
                        let better = dp[end].as_ref().map_or(true, |(c, _)| new_cost < *c);
                        if better {
                            let mut s = base_str.clone();
                            s.push(ch);
                            dp[end] = Some((new_cost, s));
                        }
                    }
                } else if fuzzy && is_pinyin_syllable_shape(sub) {
                    if let Some(ch) = Self::lookup_first_fuzzy_syllable_char(sub) {
                        let end = i + slen;
                        let new_cost = base_cost + 13 - (slen.min(4) as u32);
                        let better = dp[end].as_ref().map_or(true, |(c, _)| new_cost < *c);
                        if better {
                            let mut s = base_str.clone();
                            s.push(ch);
                            dp[end] = Some((new_cost, s));
                        }
                    }
                }
            }
        }
        dp[n].as_ref().map(|(_, s)| s.clone())
    }

    /// Longest-prefix greedy sentence segmenter complementing DP segmentation when a continuous
    /// multi-word Pinyin query ends with a partial syllable tail.
    #[allow(dead_code)]
    pub fn segment_longest_prefix(q: &str) -> Option<String> {
        let n = q.len();
        if n < 3 || n > 48 || !q.is_ascii() {
            return None;
        }
        let mut out = String::new();
        let mut pos = 0usize;
        let mut matched_any = false;
        while pos < n {
            let rem = &q[pos..];
            let mut best_len = 0usize;
            let mut best_word: Option<&'static str> = None;
            for &(pk, phrases) in PHRASE_DICT.iter() {
                if rem.starts_with(pk) && pk.len() > best_len {
                    best_len = pk.len();
                    best_word = Some(phrases[0]);
                }
            }
            if let Some(word) = best_word {
                out.push_str(word);
                pos += best_len;
                matched_any = true;
                continue;
            }
            let max_syl = rem.len().min(6);
            let mut syl_hit = false;
            for slen in (1..=max_syl).rev() {
                if let Some(chars) = Self::lookup_syllable(&rem[..slen]) {
                    if let Some(ch) = chars.chars().next() {
                        out.push(ch);
                        pos += slen;
                        matched_any = true;
                        syl_hit = true;
                        break;
                    }
                }
            }
            if !syl_hit {
                if let Some(chars) = Self::prefix_syllable(rem) {
                    if let Some(ch) = chars.chars().next() {
                        out.push(ch);
                        matched_any = true;
                    }
                }
                break;
            }
        }
        if matched_any && !out.is_empty() {
            Some(out)
        } else {
            None
        }
    }

    fn phrase_score(&self, pinyin: &str, cand: &str) -> u32 {
        let local_phrase = self
            .user_phrases
            .iter()
            .find(|(py, hz, _)| py == pinyin && hz == cand)
            .map_or(0, |(_, _, f)| *f);
        let global_phrase = if self.sync_global_freq {
            let mut g = ImeGuard::acquire(&GLOBAL_USER_PHRASES);
            g.inner_mut()
                .as_ref()
                .and_then(|v| {
                    v.iter()
                        .find(|(py, hz, _)| py == pinyin && hz == cand)
                        .map(|(_, _, f)| *f)
                })
                .unwrap_or(0)
        } else {
            0
        };
        let p_freq = local_phrase.max(global_phrase);
        let w_freq = self.freq_score(cand);
        p_freq.saturating_mul(1000).saturating_add(w_freq)
    }

    fn freq_score(&self, cand: &str) -> u32 {
        let local = self
            .user_freq
            .iter()
            .find(|(k, _)| k == cand)
            .map_or(0, |(_, f)| *f);
        if !self.sync_global_freq {
            return local;
        }
        let global = {
            let mut g = ImeGuard::acquire(&GLOBAL_USER_FREQ);
            g.inner_mut()
                .as_ref()
                .and_then(|v| v.iter().find(|(k, _)| k == cand).map(|(_, f)| *f))
                .unwrap_or(0)
        };
        local.max(global)
    }

    /// Collects ranked UTF-8 candidates: learned user phrases -> exact phrases (disk + built-in) ->
    /// fuzzy phrases -> sentence segmentation -> exact/fuzzy single chars -> prefix phrases ->
    /// prefix chars -> frequency-adaptive user boost.
    pub fn all_candidates(&self) -> Vec<String> {
        fn push_unique(out: &mut Vec<String>, s: String) {
            if !out.iter().any(|x| x == &s) && out.len() < MAX_CANDIDATES {
                out.push(s);
            }
        }
        let mut out: Vec<String> = Vec::new();
        if self.buf.is_empty() {
            return out;
        }
        if self.sync_global_freq {
            ensure_global_user_dict_loaded();
        }
        let expanded = if self.shuangpin {
            Self::decode_shuangpin(&self.buf)
        } else {
            self.buf.clone()
        };
        let q = expanded.as_str();
        let q_fuzzy = if self.fuzzy {
            Some(fuzzy_canonical_str(q))
        } else {
            None
        };

        // 0. Learned frequency-adaptive user phrases (ranked first for matching Pinyin)
        let mut learned_exact: Vec<(String, u32)> = Vec::new();
        let mut learned_prefix: Vec<(String, u32)> = Vec::new();
        for (py, hz, freq) in &self.user_phrases {
            if py == q {
                learned_exact.push((hz.clone(), *freq));
            } else if q.len() >= 2 && py.starts_with(q) {
                learned_prefix.push((hz.clone(), *freq));
            }
        }
        if self.sync_global_freq {
            let mut g = ImeGuard::acquire(&GLOBAL_USER_PHRASES);
            if let Some(vec) = g.inner_mut().as_ref() {
                for (py, hz, freq) in vec {
                    if py == q {
                        if let Some(ex) = learned_exact.iter_mut().find(|(h, _)| h == hz) {
                            ex.1 = ex.1.max(*freq);
                        } else {
                            learned_exact.push((hz.clone(), *freq));
                        }
                    } else if q.len() >= 2 && py.starts_with(q) {
                        if let Some(ex) = learned_prefix.iter_mut().find(|(h, _)| h == hz) {
                            ex.1 = ex.1.max(*freq);
                        } else {
                            learned_prefix.push((hz.clone(), *freq));
                        }
                    }
                }
            }
        }
        learned_exact.sort_by(|a, b| b.1.cmp(&a.1));
        for (w, _) in learned_exact {
            push_unique(&mut out, w);
        }

        // Snapshot relevant matches from external disk dictionary under one brief lock
        let (disk_exact, disk_fuzzy, disk_prefix, disk_fuzzy_prefix) = {
            let mut exact = Vec::new();
            let mut fz = Vec::new();
            let mut pref = Vec::new();
            let mut fz_pref = Vec::new();
            let mut g = ImeGuard::acquire(&DISK_DICT);
            if let Some(map) = g.inner_mut().as_ref() {
                if let Some(words) = map.get(q) {
                    exact.extend(words.iter().cloned());
                }
                if q.len() >= 2 || q_fuzzy.is_some() {
                    for (k, words) in map.iter() {
                        if k == q {
                            continue;
                        }
                        if let Some(ref qf) = q_fuzzy {
                            let kf = fuzzy_canonical_str(k);
                            if kf == *qf {
                                fz.extend(words.iter().cloned());
                                continue;
                            }
                            if q.len() >= 2 && !k.starts_with(q) && kf.starts_with(qf.as_str()) {
                                fz_pref.extend(words.iter().cloned());
                            }
                        }
                        if q.len() >= 2 && k.starts_with(q) {
                            pref.extend(words.iter().cloned());
                        }
                    }
                }
            }
            (exact, fz, pref, fz_pref)
        };

        // 1. Exact multi-character phrase match (disk overlay + built-in)
        for w in disk_exact {
            push_unique(&mut out, w);
        }
        for &(k, phrases) in PHRASE_DICT.iter() {
            if k == q {
                for &p in phrases {
                    push_unique(&mut out, String::from(p));
                }
            }
        }

        // 2. Fuzzy exact multi-character phrase match (when fuzzy mode enabled)
        if let Some(ref qf) = q_fuzzy {
            for w in disk_fuzzy {
                push_unique(&mut out, w);
            }
            for &(k, phrases) in PHRASE_DICT.iter() {
                if k != q && fuzzy_canonical_str(k) == *qf {
                    for &p in phrases {
                        push_unique(&mut out, String::from(p));
                    }
                }
            }
        }

        // 3. Continuous multi-syllable sentence prediction (DP + longest-prefix fallback)
        if out.is_empty() && Self::lookup_syllable(q).is_none() {
            if let Some(sent) = Self::segment_sentence(q, self.fuzzy) {
                push_unique(&mut out, sent);
            } else if let Some(sent) = Self::segment_longest_prefix(q) {
                push_unique(&mut out, sent);
            }
        }

        // 4. Exact single-character syllable match
        if let Some(chars) = Self::lookup_syllable(q) {
            for ch in chars.chars() {
                let mut s = String::new();
                s.push(ch);
                push_unique(&mut out, s);
            }
        }

        // 5. Fuzzy single-character syllable match
        if self.fuzzy && is_pinyin_syllable_shape(q) {
            Self::collect_fuzzy_syllable_chars(q, &mut out);
        }

        // 6. Prefix phrase predictions (only when query >= 2 letters)
        if q.len() >= 2 {
            learned_prefix.sort_by(|a, b| b.1.cmp(&a.1));
            for (w, _) in learned_prefix {
                push_unique(&mut out, w);
            }
            for w in disk_prefix {
                push_unique(&mut out, w);
            }
            for &(k, phrases) in PHRASE_DICT.iter() {
                if k != q && k.starts_with(q) {
                    for &p in phrases {
                        push_unique(&mut out, String::from(p));
                    }
                }
            }
            if let Some(ref qf) = q_fuzzy {
                for w in disk_fuzzy_prefix {
                    push_unique(&mut out, w);
                }
                for &(k, phrases) in PHRASE_DICT.iter() {
                    if k != q && !k.starts_with(q) && fuzzy_canonical_str(k).starts_with(qf.as_str())
                    {
                        for &p in phrases {
                            push_unique(&mut out, String::from(p));
                        }
                    }
                }
            }
        }

        // 7. Prefix single-character fallback if still few matches
        if out.len() < 5 {
            if let Some(chars) = Self::prefix_syllable(q) {
                for ch in chars.chars() {
                    let mut s = String::new();
                    s.push(ch);
                    push_unique(&mut out, s);
                }
            }
        }

        // 8. Learned user frequency boost (stable reorder within matched candidates)
        if out.len() > 1 {
            let any_freq = out.iter().any(|c| self.phrase_score(q, c) > 0);
            if any_freq {
                out.sort_by(|a, b| self.phrase_score(q, b).cmp(&self.phrase_score(q, a)));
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
        let learned_py = if self.shuangpin {
            Self::decode_shuangpin(&self.buf)
        } else {
            self.buf.clone()
        };
        if !learned_py.is_empty() {
            let _ = self.learn_phrase(&learned_py, &picked);
        } else {
            bump_freq_vec(&mut self.user_freq, &picked, 1);
            if self.sync_global_freq {
                let mut g = ImeGuard::acquire(&GLOBAL_USER_FREQ);
                let global = g.inner_mut().get_or_insert_with(Vec::new);
                bump_freq_vec(global, &picked, 1);
            }
        }
        self.buf.clear();
        self.page = 0;
        if self.sync_global_freq {
            crate::serial_println!("[wmos] ime commit len={}", picked.len());
        }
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
        if let Some(s) = self.select_page_index(0, DEFAULT_PAGE_SIZE) {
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
        Self::query_preview_with(pinyin, false, false)
    }

    /// Static helper for CLI testing with optional Shuangpin and Fuzzy Pinyin modes.
    #[allow(dead_code)]
    pub fn query_preview_with(pinyin: &str, shuangpin: bool, fuzzy: bool) -> Vec<String> {
        let mut tmp = Self::new();
        tmp.enabled = true;
        tmp.shuangpin = shuangpin;
        tmp.fuzzy = fuzzy;
        for b in pinyin.bytes() {
            tmp.push_char(b.to_ascii_lowercase());
        }
        tmp.all_candidates()
    }

    /// Comprehensive self-test verifying full Pinyin, Ziranma Shuangpin, Fuzzy Pinyin,
    /// user frequency boost, dictionary/freq config parsing, and multi-page pagination.
    #[allow(dead_code)]
    pub fn ime_selftest() -> bool {
        let mut ime = Self::new_isolated();
        let type_str = |eng: &mut PinyinIme, s: &str| {
            eng.clear();
            for b in s.bytes() {
                eng.push_char(b.to_ascii_lowercase());
            }
        };

        // 1. Full-pinyin phrase match + expanded technical dictionary check
        if dict_entry_count() < PHRASE_DICT.len() {
            return false;
        }
        type_str(&mut ime, "nihao");
        let full_cands = ime.all_candidates();
        if full_cands.first().map(|s| s.as_str()) != Some("你好") {
            return false;
        }
        type_str(&mut ime, "shuangpin");
        if ime.all_candidates().first().map(|s| s.as_str()) != Some("双拼") {
            return false;
        }
        type_str(&mut ime, "rengongzhineng");
        if ime.all_candidates().first().map(|s| s.as_str()) != Some("人工智能") {
            return false;
        }

        // 2. Ziranma Shuangpin expansion (`nihc` -> `nihao` -> `你好`, `vsgo` -> `中国`, `ulpb` -> `双拼`)
        ime.set_shuangpin(true);
        if !ime.is_shuangpin() {
            return false;
        }
        if Self::decode_shuangpin("nihc") != "nihao"
            || Self::decode_shuangpin("vsgo") != "zhongguo"
            || Self::decode_shuangpin("ulpb") != "shuangpin"
            || Self::decode_shuangpin("jbig") != "jincheng"
            || Self::decode_shuangpin("anqr") != "anquan"
        {
            return false;
        }
        type_str(&mut ime, "nihc");
        if ime.all_candidates().first().map(|s| s.as_str()) != Some("你好") {
            return false;
        }
        type_str(&mut ime, "vsgo");
        if ime.all_candidates().first().map(|s| s.as_str()) != Some("中国") {
            return false;
        }
        ime.set_shuangpin(false);
        if ime.is_shuangpin() {
            return false;
        }

        // 3. Fuzzy Pinyin mode (`zh<->z`, `ch<->c`, `sh<->s`, `l<->n`, `in<->ing`, `en<->eng`, `an<->ang`)
        ime.set_fuzzy(true);
        if !ime.is_fuzzy() {
            return false;
        }
        type_str(&mut ime, "zongguo");
        if ime.all_candidates().first().map(|s| s.as_str()) != Some("中国") {
            return false;
        }
        type_str(&mut ime, "senzeng");
        if ime.all_candidates().first().map(|s| s.as_str()) != Some("深圳") {
            return false;
        }
        type_str(&mut ime, "leicun");
        if ime.all_candidates().first().map(|s| s.as_str()) != Some("内存") {
            return false;
        }
        type_str(&mut ime, "beijin");
        if ime.all_candidates().first().map(|s| s.as_str()) != Some("北京") {
            return false;
        }
        type_str(&mut ime, "fanda");
        if ime.all_candidates().first().map(|s| s.as_str()) != Some("访达") {
            return false;
        }
        type_str(&mut ime, "cengxu");
        if ime.all_candidates().first().map(|s| s.as_str()) != Some("程序") {
            return false;
        }
        ime.set_fuzzy(false);
        if ime.is_fuzzy() {
            return false;
        }

        // 4. User frequency boost (commit 2nd candidate `"拟好"`, verify it rises to #1)
        type_str(&mut ime, "nihao");
        let before = ime.all_candidates();
        if before.len() < 2 || before[0] != "你好" || before[1] != "拟好" {
            return false;
        }
        if ime.select_page_index(1, DEFAULT_PAGE_SIZE).as_deref() != Some("拟好") {
            return false;
        }
        type_str(&mut ime, "nihao");
        let after = ime.all_candidates();
        if after.first().map(|s| s.as_str()) != Some("拟好") {
            return false;
        }

        // 5. External dictionary + user_freq config parser/serializer round-trip
        let parsed_dict = parse_dict_str("# comment\nweimeng=威梦,威梦系统\nkaifa=开发,开发者\n");
        if parsed_dict.len() != 2
            || parsed_dict
                .get("weimeng")
                .and_then(|v| v.first())
                .map(|s| s.as_str())
                != Some("威梦")
        {
            return false;
        }
        let cfg_text = format_user_freq(&[
            (String::from("拟好"), 7),
            (String::from("双拼"), 15),
        ]);
        let parsed_freq = parse_user_freq_str(&cfg_text);
        if parsed_freq.len() != 2 || parsed_freq[0].0 != "双拼" || parsed_freq[0].1 != 15 {
            return false;
        }

        // 6. Multi-page candidate pagination (`shi` has 8+ chars and phrases -> >= 2 pages)
        type_str(&mut ime, "shi");
        if ime.page_index() != 0 || ime.total_pages() < 2 {
            return false;
        }
        if ime.prev_page() {
            return false;
        }
        let (p0, has_prev0, has_next0) = ime.candidates_page(DEFAULT_PAGE_SIZE);
        if p0.len() != DEFAULT_PAGE_SIZE || has_prev0 || !has_next0 {
            return false;
        }
        if !ime.next_page(DEFAULT_PAGE_SIZE) || ime.page_index() != 1 {
            return false;
        }
        let (p1, has_prev1, _has_next1) = ime.candidates_page(DEFAULT_PAGE_SIZE);
        if p1.is_empty() || !has_prev1 || p1[0] == p0[0] {
            return false;
        }
        if !ime.prev_page() || ime.page_index() != 0 {
            return false;
        }

        true
    }

    /// Verifies v74.0.0 IME Pro upgrades: 80+ multi-syllable phrases + sentence segmentation,
    /// frequency-adaptive user dictionary learning & `/disk/ime_user.dict` codec, Xiaohe Shuangpin
    /// decoding, smart CJK punctuation pairing, and full `ime_selftest()` backward compatibility.
    #[allow(dead_code)]
    pub fn ime_v74_pro_selftest() -> bool {
        if !Self::ime_selftest() {
            return false;
        }
        if PHRASE_DICT.len() < 80 {
            return false;
        }

        let mut ime = Self::new_isolated();
        let type_str = |eng: &mut PinyinIme, s: &str| {
            eng.clear();
            for b in s.bytes() {
                eng.push_char(b.to_ascii_lowercase());
            }
        };

        // 1. Everyday multi-syllable phrase lookup + multi-word sentence segmentation
        let required_phrases: [(&str, &str); 14] = [
            ("nihao", "你好"),
            ("zhongguo", "中国"),
            ("pingguo", "苹果"),
            ("caozuoxitong", "操作系统"),
            ("xiezuo", "写作"),
            ("wenjian", "文件"),
            ("shezhi", "设置"),
            ("yinyue", "音乐"),
            ("liulanqi", "浏览器"),
            ("tianqi", "天气"),
            ("ditu", "地图"),
            ("youjian", "邮件"),
            ("zhaopian", "照片"),
            ("jieping", "截屏"),
        ];
        for &(py, expected) in &required_phrases {
            type_str(&mut ime, py);
            if ime.all_candidates().first().map(|s| s.as_str()) != Some(expected) {
                return false;
            }
        }
        type_str(&mut ime, "nihaozhongguo");
        if ime.all_candidates().first().map(|s| s.as_str()) != Some("你好中国") {
            return false;
        }
        type_str(&mut ime, "woshizhongguoren");
        if ime.all_candidates().first().map(|s| s.as_str()) != Some("我是中国人") {
            return false;
        }
        if Self::segment_longest_prefix("xiezuowenjian").as_deref() != Some("写作文件") {
            return false;
        }

        // 2. Frequency-adaptive user dictionary learning + `/disk/ime_user.dict` round-trip
        if !ime.learn_phrase("weimengos", "威梦桌面") {
            return false;
        }
        type_str(&mut ime, "weimengos");
        if ime.all_candidates().first().map(|s| s.as_str()) != Some("威梦桌面") {
            return false;
        }
        if !ime.learn_phrase("nihao", "你好呀") {
            return false;
        }
        type_str(&mut ime, "nihao");
        if ime.all_candidates().first().map(|s| s.as_str()) != Some("你好呀") {
            return false;
        }
        let encoded_dict = format_user_phrase_dict(&[
            (String::from("weimengos"), String::from("威梦桌面"), 5),
            (String::from("nihao"), String::from("你好呀"), 2),
        ]);
        let decoded_dict = parse_user_phrase_dict_str(&encoded_dict);
        if decoded_dict.len() != 2
            || decoded_dict[0].0 != "weimengos"
            || decoded_dict[0].1 != "威梦桌面"
            || decoded_dict[0].2 != 5
        {
            return false;
        }

        // 3. Xiaohe Shuangpin (小鹤双拼) mode toggle + decoding
        ime.set_shuangpin(true);
        if !ime.is_shuangpin() {
            return false;
        }
        if Self::decode_shuangpin("xpzo") != "xiezuo"
            || Self::decode_shuangpin("jppk") != "jieping"
            || Self::decode_shuangpin("pkgo") != "pingguo"
        {
            return false;
        }
        type_str(&mut ime, "xpzo");
        if ime.all_candidates().first().map(|s| s.as_str()) != Some("写作") {
            return false;
        }
        type_str(&mut ime, "jppk");
        if ime.all_candidates().first().map(|s| s.as_str()) != Some("截屏") {
            return false;
        }
        ime.set_shuangpin(false);
        if ime.is_shuangpin() {
            return false;
        }

        // 4. Smart CJK punctuation pairing & toggle
        if !ime.is_smart_punct() {
            return false;
        }
        if ime.convert_punct(b'"') != Some("\u{201C}")
            || ime.convert_punct(b'"') != Some("\u{201D}")
            || ime.convert_punct(b'"') != Some("\u{201C}")
            || ime.convert_punct(b'"') != Some("\u{201D}")
            || ime.convert_punct(b'(') != Some("（")
            || ime.convert_punct(b')') != Some("）")
            || ime.convert_punct(b'<') != Some("《")
            || ime.convert_punct(b'>') != Some("》")
            || ime.convert_punct(b',') != Some("，")
            || ime.convert_punct(b'.') != Some("。")
            || ime.convert_punct(b'?') != Some("？")
            || ime.convert_punct(b'!') != Some("！")
        {
            return false;
        }
        if ime.toggle_smart_punct() || ime.convert_punct(b',') != None {
            return false;
        }
        if !ime.toggle_smart_punct() || ime.convert_punct(b',') != Some("，") {
            return false;
        }
        ime.set_enabled(false);
        if ime.convert_punct(b'.').is_some() {
            return false;
        }

        true
    }
}
