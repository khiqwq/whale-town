// 由 python -m mingyue 生成（mingyue/magpie_settings.py），别手改：编制或 magpie 的模型目录一变就重写，
// 然后让 magpie 重新载入插件。每个 agent 两条：模型、思考强度；值在 ~/.config/mingyue/magpie.json 的 lanes 下。
export const SETTINGS = [
  {
    "key": "default-effort",
    "label": "所有 agent · 思考强度",
    "hint": "下面某个 agent 选「跟随默认」时用这个（看板里给它单独设过的，先用看板的）",
    "type": "choice",
    "options": [
      {
        "value": "default",
        "label": "跟随溟月自己的配置"
      },
      {
        "value": "low",
        "label": "low · 快、省"
      },
      {
        "value": "medium",
        "label": "medium"
      },
      {
        "value": "high",
        "label": "high · 更仔细"
      },
      {
        "value": "max",
        "label": "max · 最仔细、最慢"
      }
    ],
    "default": "default",
    "path": "defaults.effort"
  },
  {
    "key": "hub-effort",
    "label": "中枢 · 思考强度",
    "type": "choice",
    "options": [
      {
        "value": "default",
        "label": "跟随默认"
      },
      {
        "value": "low",
        "label": "low · 快、省"
      },
      {
        "value": "medium",
        "label": "medium"
      },
      {
        "value": "high",
        "label": "high · 更仔细"
      },
      {
        "value": "max",
        "label": "max · 最仔细、最慢"
      }
    ],
    "default": "default",
    "path": "lanes.hub.effort"
  },
  {
    "key": "farm-effort",
    "label": "农长 · 思考强度",
    "type": "choice",
    "options": [
      {
        "value": "default",
        "label": "跟随默认"
      },
      {
        "value": "low",
        "label": "low · 快、省"
      },
      {
        "value": "medium",
        "label": "medium"
      },
      {
        "value": "high",
        "label": "high · 更仔细"
      },
      {
        "value": "max",
        "label": "max · 最仔细、最慢"
      }
    ],
    "default": "default",
    "path": "lanes.farm.effort"
  },
  {
    "key": "store-effort",
    "label": "仓管 · 思考强度",
    "type": "choice",
    "options": [
      {
        "value": "default",
        "label": "跟随默认"
      },
      {
        "value": "low",
        "label": "low · 快、省"
      },
      {
        "value": "medium",
        "label": "medium"
      },
      {
        "value": "high",
        "label": "high · 更仔细"
      },
      {
        "value": "max",
        "label": "max · 最仔细、最慢"
      }
    ],
    "default": "default",
    "path": "lanes.store.effort"
  },
  {
    "key": "shop-effort",
    "label": "掌柜 · 思考强度",
    "type": "choice",
    "options": [
      {
        "value": "default",
        "label": "跟随默认"
      },
      {
        "value": "low",
        "label": "low · 快、省"
      },
      {
        "value": "medium",
        "label": "medium"
      },
      {
        "value": "high",
        "label": "high · 更仔细"
      },
      {
        "value": "max",
        "label": "max · 最仔细、最慢"
      }
    ],
    "default": "default",
    "path": "lanes.shop.effort"
  },
  {
    "key": "cook-effort",
    "label": "厨长 · 思考强度",
    "type": "choice",
    "options": [
      {
        "value": "default",
        "label": "跟随默认"
      },
      {
        "value": "low",
        "label": "low · 快、省"
      },
      {
        "value": "medium",
        "label": "medium"
      },
      {
        "value": "high",
        "label": "high · 更仔细"
      },
      {
        "value": "max",
        "label": "max · 最仔细、最慢"
      }
    ],
    "default": "default",
    "path": "lanes.cook.effort"
  },
  {
    "key": "buy-effort",
    "label": "采购 · 思考强度",
    "type": "choice",
    "options": [
      {
        "value": "default",
        "label": "跟随默认"
      },
      {
        "value": "low",
        "label": "low · 快、省"
      },
      {
        "value": "medium",
        "label": "medium"
      },
      {
        "value": "high",
        "label": "high · 更仔细"
      },
      {
        "value": "max",
        "label": "max · 最仔细、最慢"
      }
    ],
    "default": "default",
    "path": "lanes.buy.effort"
  },
  {
    "key": "dip-effort",
    "label": "外交 · 思考强度",
    "type": "choice",
    "options": [
      {
        "value": "default",
        "label": "跟随默认"
      },
      {
        "value": "low",
        "label": "low · 快、省"
      },
      {
        "value": "medium",
        "label": "medium"
      },
      {
        "value": "high",
        "label": "high · 更仔细"
      },
      {
        "value": "max",
        "label": "max · 最仔细、最慢"
      }
    ],
    "default": "default",
    "path": "lanes.dip.effort"
  },
  {
    "key": "intel-effort",
    "label": "情报 · 思考强度",
    "type": "choice",
    "options": [
      {
        "value": "default",
        "label": "跟随默认"
      },
      {
        "value": "low",
        "label": "low · 快、省"
      },
      {
        "value": "medium",
        "label": "medium"
      },
      {
        "value": "high",
        "label": "high · 更仔细"
      },
      {
        "value": "max",
        "label": "max · 最仔细、最慢"
      }
    ],
    "default": "default",
    "path": "lanes.intel.effort"
  },
  {
    "key": "ledger-effort",
    "label": "总账 · 思考强度",
    "type": "choice",
    "options": [
      {
        "value": "default",
        "label": "跟随默认"
      },
      {
        "value": "low",
        "label": "low · 快、省"
      },
      {
        "value": "medium",
        "label": "medium"
      },
      {
        "value": "high",
        "label": "high · 更仔细"
      },
      {
        "value": "max",
        "label": "max · 最仔细、最慢"
      }
    ],
    "default": "default",
    "path": "lanes.ledger.effort"
  }
]
